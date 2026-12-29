//! C# parser plugin - full-parse mode.
//!
//! Handles `.cs` files. Parses source with tree-sitter-c-sharp directly.

use intentumdiff_plugin_sdk::{
    cst::CstNode,
    hash::structural_hash_with_memo,
    tree::{SemanticNode, SemanticNodeBuilder},
};

wit_bindgen::generate!({
    path: "wit/plugin.wit",
    world: "parser-plugin",
});

use crate::exports::intentdiff::plugin::parser::ExamplePair;
use crate::exports::intentdiff::plugin::parser::Guest;
use crate::exports::intentdiff::plugin::parser::LanguageInfoRecord;
use crate::exports::intentdiff::plugin::parser::ParserMode;

const PLUGIN_METADATA: &str = include_str!("../plugin_metadata.info");

fn language_info_for(ids: Vec<String>) -> Vec<LanguageInfoRecord> {
    let metadata = intentumdiff_plugin_sdk::metadata::parse_plugin_metadata(PLUGIN_METADATA);
    ids.into_iter()
        .map(|language_id| {
            let info = metadata.language_or_default(&language_id);
            LanguageInfoRecord {
                language_id: info.language_id,
                language_name: info.language_name,
                language_short_name: info.language_short_name,
                monaco_language: info.monaco_language,
                default_filename: info.default_filename,
                language_file_extensions: info.language_file_extensions,
                author: metadata.author().to_string(),
                plugin_version: metadata.plugin_version().to_string(),
                last_updated: metadata.last_updated().to_string(),
            }
        })
        .collect()
}
struct CSharpParser;

const TRIVIA: &[&str] = &[
    "comment",
    "line_comment",
    "block_comment",
    "whitespace",
    "single_line_comment",
    "multiline_comment",
];

const SEMANTIC_TYPES: &[&str] = &[
    // Root
    "compilation_unit",
    // Namespace / using
    "namespace_declaration",
    "file_scoped_namespace_declaration",
    "using_directive",
    // Type declarations
    "class_declaration",
    "interface_declaration",
    "struct_declaration",
    "record_declaration",
    "record_struct_declaration",
    "enum_declaration",
    "delegate_declaration",
    // Members
    "method_declaration",
    "constructor_declaration",
    "destructor_declaration",
    "property_declaration",
    "indexer_declaration",
    "event_declaration",
    "field_declaration",
    "operator_declaration",
    "conversion_operator_declaration",
    "enum_member_declaration",
    // Statements
    "local_declaration_statement",
    "expression_statement",
    "return_statement",
    "throw_statement",
    "if_statement",
    "for_statement",
    "foreach_statement",
    "while_statement",
    "do_statement",
    "try_statement",
    "catch_clause",
    "finally_clause",
    "switch_statement",
    "switch_expression",
    "lock_statement",
    "using_statement",
    "yield_statement",
    "break_statement",
    "continue_statement",
    "goto_statement",
    "labeled_statement",
    "checked_statement",
    "unchecked_statement",
    "unsafe_statement",
    "fixed_statement",
    // Expressions
    "assignment_expression",
    "invocation_expression",
    "object_creation_expression",
    "lambda_expression",
    "anonymous_method_expression",
    "await_expression",
    "query_expression",
    // Types / identifiers
    "identifier",
    "qualified_name",
    // Type nodes — must be semantic so ``var`` (implicit_type) and explicit
    // types (predefined_type like ``int``, generic_name like ``List<T>``)
    // produce distinct semantic trees. Without these, ``var count = ...`` and
    // ``int count = ...`` produce shape-identical trees because the type
    // token gets dropped (see ``test_csharp_var_to_explicit_type_preserves_initializer``
    // and ``docs/NOISE_SUPPRESSION_RETUNE.md`` Phase D).
    "implicit_type",
    "predefined_type",
    "generic_name",
    "array_type",
    "nullable_type",
    "pointer_type",
    "ref_type",
    "tuple_type",
    "string_literal",
    "integer_literal",
    "boolean_literal",
    "null_literal",
    // Attributes
    "attribute",
    "attribute_list",
    // Declaration modifiers (`public`, `readonly`, `static`, `const`, `ref`, `out`,
    // `params`, ...). They are anonymous-keyword leaves in the CST and were dropped from
    // the projection, so adding `readonly` to a field produced an identical semantic tree
    // (issue #4). Each modifier is a leaf labelled with its keyword text.
    "modifier",
];

fn is_semantic(node_type: &str) -> bool {
    SEMANTIC_TYPES.contains(&node_type)
}

fn label_for(node: &CstNode) -> String {
    if node.is_leaf() {
        return node.text_or_empty().to_string();
    }
    // Literal containers label with their captured source text (SDK-shared, issue #47).
    if let Some(label) = intentumdiff_plugin_sdk::ts_convert::literal_label(node) {
        return label;
    }
    match node.node_type.as_str() {
        // Type nodes: use the source text so ``var`` and ``int`` produce
        // distinct labels even though both are leaf-like wrappers.
        "implicit_type" | "predefined_type" | "generic_name" | "array_type"
        | "nullable_type" | "pointer_type" | "ref_type" | "tuple_type" => {
            return node.text_or_empty().to_string();
        }
        "class_declaration"
        | "interface_declaration"
        | "struct_declaration"
        | "record_declaration"
        | "record_struct_declaration"
        | "enum_declaration"
        | "delegate_declaration"
        | "namespace_declaration"
        | "file_scoped_namespace_declaration" => {
            for child in &node.children {
                if child.node_type == "identifier" || child.node_type == "qualified_name" {
                    return child.text_or_empty().to_string();
                }
            }
        }
        "method_declaration"
        | "constructor_declaration"
        | "destructor_declaration"
        | "property_declaration"
        | "event_declaration" => {
            for child in &node.children {
                if child.node_type == "identifier" {
                    return child.text_or_empty().to_string();
                }
            }
        }
        "attribute" => {
            for child in &node.children {
                if child.node_type == "identifier" || child.node_type == "qualified_name" {
                    return child.text_or_empty().to_string();
                }
            }
        }
        "using_directive" => {
            for child in &node.children {
                if child.node_type == "qualified_name" || child.node_type == "identifier" {
                    return child.text_or_empty().to_string();
                }
            }
        }
        _ => {}
    }
    for child in &node.children {
        if child.node_type == "identifier" {
            return child.text_or_empty().to_string();
        }
    }
    node.node_type.clone()
}

fn is_class_like(node_type: &str) -> bool {
    matches!(
        node_type,
        "class_declaration"
            | "interface_declaration"
            | "struct_declaration"
            | "record_declaration"
            | "record_struct_declaration"
            | "enum_declaration"
    )
}

fn is_method_like(node_type: &str) -> bool {
    matches!(
        node_type,
        "method_declaration"
            | "constructor_declaration"
            | "destructor_declaration"
            | "property_declaration"
            | "operator_declaration"
    )
}

fn convert(
    node: &CstNode,
    id_prefix: &str,
    parent_class: Option<&str>,
    memo: &mut std::collections::HashMap<usize, String>,
) -> Option<SemanticNode> {
    convert_semantic_classed(
        node,
        id_prefix,
        parent_class,
        memo,
        &|_| false,
        &is_semantic,
        &is_class_like,
        &is_method_like,
        &label_for,
    )
}



use intentumdiff_plugin_sdk::ts_convert::{convert_semantic_classed, node_to_cst};

/// Deepest tree-sitter tree the recursive CST conversion will walk. Some inputs nest one
/// level per character or line (`[[[[`, `((((`), and a few thousand levels overflow the
/// stack, which in the Wasm sandbox is a trap rather than an error. In the sandbox the stack
/// holds about 800 levels, so this leaves half of it free.
const MAX_TREE_DEPTH: usize = 400;

/// Deepest JSON nesting of the output: two levels for each node of the deepest tree. The engine
/// reads far deeper ones and cuts them itself (core #428). Before that it read 128 levels, and a
/// file with a chain of forty calls was refused either way.
const MAX_OUTPUT_JSON_DEPTH: usize = 2 * MAX_TREE_DEPTH + 2;

/// The same limit for a file with syntax errors, where deep nesting is mostly the grammar's
/// recovery and not something the author wrote. It is the depth every JSON reader takes, and
/// the depth the SDK's hostile-input check reads.
const MAX_BROKEN_JSON_DEPTH: usize = 128;

fn error_envelope(message: &str) -> String {
    serde_json::json!({ "error": message }).to_string()
}

/// Depth of the tree-sitter tree, measured without recursion.
fn tree_depth(root: tree_sitter::Node<'_>) -> usize {
    let mut cursor = root.walk();
    let (mut depth, mut max) = (1usize, 1usize);
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            max = max.max(depth);
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return max;
            }
            depth -= 1;
        }
    }
}

/// Nesting depth of serialised JSON (strings skipped).
fn json_depth(text: &str) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for byte in text.bytes() {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'[' | b'{' => {
                    depth += 1;
                    max = max.max(depth);
                }
                b']' | b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    max
}

fn bounded_output(json: String, has_errors: bool) -> String {
    let limit = if has_errors { MAX_BROKEN_JSON_DEPTH } else { MAX_OUTPUT_JSON_DEPTH };
    let depth = json_depth(&json);
    if depth > limit {
        return error_envelope(&format!(
            "CSharp semantic tree nests {depth} JSON levels deep (limit {limit})"
        ));
    }
    json
}

/// The syntax tree, and whether the grammar found errors in the file.
fn parse_source(source: &str) -> Result<(CstNode, bool), String> {
    let mut parser = tree_sitter::Parser::new();
    let lang = tree_sitter_c_sharp::LANGUAGE.into();
    parser
        .set_language(&lang)
        .map_err(|_| "Failed to load C# grammar".to_string())?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| "Parse failed".to_string())?;
    let depth = tree_depth(tree.root_node());
    if depth > MAX_TREE_DEPTH {
        return Err(format!("CSharp syntax tree nests {depth} levels deep (limit {MAX_TREE_DEPTH})"));
    }
    Ok((node_to_cst(tree.root_node(), source.as_bytes()), tree.root_node().has_error()))
}

fn process_impl(source: &str) -> String {
    let (root, has_errors) = match parse_source(source) {
        Ok(n) => n,
        Err(e) => return error_envelope(&e),
    };
    let mut memo: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    let sem = match convert(&root, "0", None, &mut memo) {
        Some(n) => n,
        None => return r#"{"error":"Empty semantic tree"}"#.to_string(),
    };
    match serde_json::to_string(&sem) {
        Ok(s) => bounded_output(s, has_errors),
        Err(e) => format!(r#"{{"error":"Serialisation error: {}"}}"#, e),
    }
}

impl Guest for CSharpParser {
    fn get_parser_mode() -> ParserMode {
        ParserMode::FullParse
    }
    fn grammar_id() -> String {
        "csharp".to_string()
    }
    fn detect_language(filename: String, _content: String) -> String {
        if filename.ends_with(".cs") {
            "csharp".to_string()
        } else {
            String::new()
        }
    }
    fn preprocess_source(source: String) -> String {
        source
    }
    fn example(_language: String) -> ExamplePair {
        ExamplePair {
            old: "using System;\n\nclass Greeter {\n    public void Greet(string name) {\n        Console.WriteLine(\"Hello, \" + name);\n    }\n}\n".to_string(),
            new: "using System;\n\nclass Greeter {\n    public void Greet(string name) {\n        Console.WriteLine($\"Hello, {name}!\");\n    }\n\n    public void GreetAll(string[] names) {\n        foreach (var name in names) Greet(name);\n    }\n}\n".to_string(),
        }
    }
    fn process(input: String, _language: String, _filename: String) -> String {
        process_impl(&input)
    }
    fn trivia_node_types() -> Vec<String> {
        TRIVIA.iter().map(|s| s.to_string()).collect()
    }
    fn language_ids() -> Vec<String> {
        vec!["csharp".to_string()]
    }
    fn language_info() -> Vec<LanguageInfoRecord> {
        language_info_for(Self::language_ids())
    }
    fn priority() -> i32 {
        0
    }
}

export!(CSharpParser);

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn compliance_process(source: &str) -> String {
        CSharpParser::process(source.to_string(), "csharp".to_string(), String::new())
    }

    fn compliance_detect(filename: &str, content: &str) -> String {
        CSharpParser::detect_language(filename.to_string(), content.to_string())
    }

    intentumdiff_plugin_sdk::plugin_compliance_tests! {
        process: compliance_process,
        detect_fn: compliance_detect,
        detect_cases: [
            ("example.cs", "", "csharp"),
            ("notes.unrecognised-extension", "", ""),
        ],
        grammar_id: "csharp",
        language_ids: ["csharp"],
        samples: [
            &CSharpParser::example("csharp".to_string()).old,
            &CSharpParser::example("csharp".to_string()).new,
        ],
        exported_grammar_id: CSharpParser::grammar_id,
        exported_language_ids: CSharpParser::language_ids,
    }
    use crate::exports::intentdiff::plugin::parser::Guest;
    use intentumdiff_plugin_sdk::testing as t;

    #[test]
    fn grammar_id_nonempty() {
        assert!(!CSharpParser::grammar_id().is_empty());
    }

    #[test]
    fn language_ids_contain_grammar_id() {
        let gid = CSharpParser::grammar_id();
        let ids = CSharpParser::language_ids();
        assert!(
            ids.contains(&gid),
            "language_ids {:?} must contain {:?}",
            ids,
            gid
        );
    }

    #[test]
    fn detect_language_known_ext() {
        let r = CSharpParser::detect_language("test.cs".to_string(), "".to_string());
        assert_eq!(r.as_str(), "csharp");
    }

    #[test]
    fn detect_language_unknown_ext() {
        let r =
            CSharpParser::detect_language("test.xyz_notareal_ext_9z8y".to_string(), "".to_string());
        assert_eq!(r.as_str(), "");
    }

    #[test]
    fn process_impl_empty_returns_valid_json() {
        let out = process_impl("");
        t::assert_valid_json(&out, "process(empty)");
    }

    #[test]
    fn process_impl_whitespace_returns_valid_json() {
        let out = process_impl("   \n  ");
        t::assert_valid_json(&out, "process(whitespace)");
    }

    // -- issue #4: declaration modifiers survive the semantic projection ----------------

    const READONLY_OLD: &str = "public class Probe { public int Value = 1; }\n";
    const READONLY_NEW: &str = "public class Probe { public readonly int Value = 1; }\n";

    fn tree(source: &str) -> serde_json::Value {
        let out = process_impl(source);
        t::assert_no_error(&out, "process");
        serde_json::from_str(&out).expect("valid json")
    }

    /// Every node as (node_type, label, [start_line, start_col, end_line, end_col]).
    fn nodes(v: &serde_json::Value, out: &mut Vec<(String, String, [u64; 4])>) {
        let p = &v["position"];
        let pos = ["start_line", "start_col", "end_line", "end_col"]
            .map(|k| p[k].as_u64().expect("position field"));
        out.push((
            v["node_type"].as_str().unwrap().to_string(),
            v["label"].as_str().unwrap().to_string(),
            pos,
        ));
        for c in v["children"].as_array().into_iter().flatten() {
            nodes(c, out);
        }
    }

    fn all_nodes(source: &str) -> Vec<(String, String, [u64; 4])> {
        let mut out = Vec::new();
        nodes(&tree(source), &mut out);
        out
    }

    /// Layout-free shape: (depth-first node_type, label) plus the subtree hash of the root.
    fn shape(v: &serde_json::Value, out: &mut Vec<String>) {
        out.push(format!(
            "{}[{}]{}",
            v["node_type"].as_str().unwrap(),
            v["label"].as_str().unwrap(),
            v["structural_hash"].as_str().unwrap()
        ));
        for c in v["children"].as_array().into_iter().flatten() {
            shape(c, out);
        }
    }

    fn shape_of(source: &str) -> Vec<String> {
        let mut out = Vec::new();
        shape(&tree(source), &mut out);
        out
    }

    fn field<'a>(v: &'a serde_json::Value) -> &'a serde_json::Value {
        // compilation_unit > class_declaration > declaration_list > field_declaration
        let class = &v["children"][0];
        assert_eq!(class["node_type"], "class_declaration");
        let list = class["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["node_type"] == "declaration_list")
            .expect("declaration_list");
        let f = &list["children"][0];
        assert_eq!(f["node_type"], "field_declaration");
        f
    }

    fn modifier_labels(field: &serde_json::Value) -> Vec<String> {
        field["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["node_type"] == "modifier")
            .map(|c| c["label"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn readonly_field_modifier_is_projected() {
        let old = tree(READONLY_OLD);
        let new = tree(READONLY_NEW);
        assert_eq!(modifier_labels(field(&old)), vec!["public"]);
        assert_eq!(modifier_labels(field(&new)), vec!["public", "readonly"]);
        // The field (and so its class and root) must not hash equal across the edit.
        assert_ne!(
            field(&old)["structural_hash"],
            field(&new)["structural_hash"]
        );
        assert_ne!(old["structural_hash"], new["structural_hash"]);
    }

    #[test]
    fn readonly_modifier_has_exact_zero_based_byte_span() {
        let new = all_nodes(READONLY_NEW);
        assert!(
            new.contains(&("modifier".into(), "readonly".into(), [0, 28, 0, 36])),
            "{new:?}"
        );
        assert!(
            new.contains(&("modifier".into(), "public".into(), [0, 21, 0, 27])),
            "{new:?}"
        );
        // Type / name / initializer leaves keep their facts and spans after the modifier.
        assert!(new.contains(&("predefined_type".into(), "int".into(), [0, 37, 0, 40])));
        assert!(new.contains(&("identifier".into(), "Value".into(), [0, 41, 0, 46])));
        assert!(new.contains(&("integer_literal".into(), "1".into(), [0, 49, 0, 50])));
        let old = all_nodes(READONLY_OLD);
        assert!(!old.iter().any(|n| n.0 == "modifier" && n.1 == "readonly"));
    }

    #[test]
    fn modifier_columns_are_utf8_bytes() {
        // `é` is two UTF-8 bytes: the modifiers after it shift by bytes, not chars.
        // "public class Café" is 18 bytes but 17 chars.
        let src = "public class Caf\u{e9} { public readonly int V = 1; }\n";
        let n = all_nodes(src);
        assert!(
            n.contains(&("modifier".into(), "readonly".into(), [0, 28, 0, 36])),
            "{n:?}"
        );
    }

    #[test]
    fn modifier_layout_is_insignificant() {
        // Layout changes positions only: labels and every hash are unchanged.
        let layout = "public class Probe\n{\n    public  readonly   int Value = 1;\n}\n";
        assert_eq!(shape_of(layout), shape_of(READONLY_NEW));
    }

    #[test]
    fn ordinary_comment_does_not_change_projected_facts() {
        // Comments never become nodes and never touch the field's facts or hash.
        let comment = "public class Probe { /* note */ public readonly int Value = 1; } // c\n";
        let labels = |src: &str| -> Vec<(String, String)> {
            all_nodes(src).into_iter().map(|(t, l, _)| (t, l)).collect()
        };
        assert_eq!(labels(comment), labels(READONLY_NEW));
        assert!(!labels(comment).iter().any(|(t, _)| t.contains("comment")));
        assert_eq!(
            field(&tree(comment))["structural_hash"],
            field(&tree(READONLY_NEW))["structural_hash"]
        );
    }

    #[test]
    fn other_modifier_edits_are_visible() {
        // static, const, access level and parameter modifiers all change the projection.
        let pairs = [
            ("class C { int X; }\n", "class C { static int X; }\n"),
            ("class C { int X = 1; }\n", "class C { const int X = 1; }\n"),
            (
                "class C { public void M() {} }\n",
                "class C { internal void M() {} }\n",
            ),
            (
                "class C { void M(int a) {} }\n",
                "class C { void M(ref int a) {} }\n",
            ),
        ];
        for (old, new) in pairs {
            assert_ne!(shape_of(old), shape_of(new), "{old:?} -> {new:?}");
        }
    }

    #[test]
    fn readonly_projection_is_deterministic() {
        assert_eq!(process_impl(READONLY_NEW), process_impl(READONLY_NEW));
        assert_eq!(process_impl(READONLY_OLD), process_impl(READONLY_OLD));
    }

    #[test]
    fn identical_source_projects_identically() {
        assert_eq!(shape_of(READONLY_OLD), shape_of(READONLY_OLD));
        assert_ne!(shape_of(READONLY_OLD), shape_of(READONLY_NEW));
    }
}

#[cfg(test)]
mod depth_limit_tests {
    use super::*;

    fn error_of(out: &str) -> Option<String> {
        // A tree can nest deeper than serde_json reads by default; an envelope never does.
        if !out.starts_with("{\"error\"") {
            return None;
        }
        let v: serde_json::Value = serde_json::from_str(out).expect("valid JSON");
        v.get("error").and_then(|e| e.as_str()).map(str::to_string)
    }

    #[test]
    fn deeply_nested_input_is_an_error_not_a_stack_overflow() {
        for input in ["[".repeat(5_000), "(".repeat(5_000), "{".repeat(5_000), "- ".repeat(5_000), "x\n".repeat(5_000)] {
            let out = process_impl(&input);
            serde_json::from_str::<serde_json::Value>(&out).expect("valid JSON");
        }
        for (open, close) in [("[", "]"), ("(", ")"), ("{", "}")] {
            let balanced = format!("{}{}", open.repeat(5_000), close.repeat(5_000));
            let out = process_impl(&balanced);
            assert!(json_depth(&out) <= MAX_OUTPUT_JSON_DEPTH, "{open}: depth {}", json_depth(&out));
            if let Some(message) = error_of(&out) {
                assert!(!message.is_empty());
            }
        }
    }

    #[test]
    fn long_chains_and_sums_are_read() {
        for (shape, expression) in [
            ("sum", vec!["1"; 151].join(" + ")),
            ("chain", format!("q{}", ".f(1)".repeat(60))),
            ("calls", format!("{}1{}", "f(".repeat(60), ")".repeat(60))),
        ] {
            let source = format!("class A {{ int x = {}; }}\n", expression);
            let out = process_impl(&source);
            assert_eq!(error_of(&out), None, "{shape}");
            assert!(json_depth(&out) > 128, "{shape}: depth {}", json_depth(&out));
        }
    }

    #[test]
    fn a_broken_file_keeps_the_depth_every_reader_takes() {
        let input = format!("{}{}", "(".repeat(256), ")".repeat(256));
        let out = process_impl(&input);
        assert!(json_depth(&out) <= MAX_BROKEN_JSON_DEPTH, "depth {}", json_depth(&out));
    }

    #[test]
    fn a_tree_past_the_limit_is_an_error() {
        let source = format!("class A {{ int x = {}; }}\n", vec!["1"; 2 * MAX_TREE_DEPTH].join(" + "));
        let out = process_impl(&source);
        assert!(error_of(&out).is_some_and(|message| !message.is_empty()));
    }

    #[test]
    fn output_the_host_cannot_read_is_an_error_envelope() {
        let input = format!("{}{}", "[{".repeat(128), "}]".repeat(128));
        let out = process_impl(&input);
        assert!(json_depth(&out) <= MAX_OUTPUT_JSON_DEPTH, "depth {}", json_depth(&out));
    }

    #[test]
    fn json_depth_skips_strings() {
        assert_eq!(json_depth(r#"{"a":["[[[{"]}"#), 2);
        assert_eq!(json_depth(r#"{"a":"\"[["}"#), 1);
    }
}
