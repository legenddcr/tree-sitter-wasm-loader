//! Minimal example of embedding the dynamic grammar loader in an editor.
//!
//! Run with:
//!   cargo run -p tree-sitter-wasm-loader --example minimal_editor

use std::path::PathBuf;

use tree_sitter_wasm_loader::{GrammarRegistry, Query, QueryCursor, StreamingIterator};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");

    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("json", workspace_root.join("fixtures/wasm/json.wasm")));

    let source = r#"{"editor": "my-editor", "languages": ["json", "rust"]}"#;
    let language = futures::executor::block_on(registry.load("json"))?;

    println!(
        "loaded grammar: is_wasm={} abi_version={} node_kinds={}",
        language.is_wasm(),
        language.abi_version(),
        language.node_kind_count()
    );

    let tree = registry.parse(&language, source, None)?;
    println!("root kind: {}", tree.root_node().kind());
    println!("sexp: {}", tree.root_node().to_sexp());

    let query_source =
        std::fs::read_to_string(workspace_root.join("fixtures/queries/json/highlights.scm"))?;
    let query = Query::new(&language, &query_source)?;
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, tree.root_node(), source.as_bytes());
    let mut captures = 0;
    while let Some(query_match) = matches.next() {
        for capture in query_match.captures() {
            let node = capture.node;
            let text = node.utf8_text(source.as_bytes())?;
            let name = query
                .capture_names()
                .get(capture.index as usize)
                .copied()
                .unwrap_or("<unknown>");
            println!("highlight @{name}: {text}");
            captures += 1;
        }
    }
    println!("total highlight captures: {captures}");
    Ok(())
}
