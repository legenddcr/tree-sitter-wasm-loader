//! Dynamic loading of Tree-sitter grammars compiled to WebAssembly.
//!
//! The editor stays native; only each grammar's lexer and generated C code run
//! inside a WebAssembly module. See `docs/DESIGN.md` for the architecture and
//! `docs/EDITOR_INTEGRATION.md` for a host-editor integration guide.
//!
//! # Build requirements
//!
//! This crate enables the `wasm` feature of `tree-sitter`, which pulls in
//! `wasmtime-c-api-impl`. That crate's build script shells out to `cmake`, so
//! `cmake` must be on `PATH` when this crate is compiled (see
//! `scripts/bootstrap-tools.sh` in this workspace). No extra tooling is needed
//! at run time beyond the `.wasm` grammars themselves.
//!
//! Grammar names must be snake_case, must match the module's
//! `tree_sitter_<name>` export, and must not contain NUL bytes.

mod error;
mod executor;
mod parser_pool;
mod registry;

pub use error::GrammarError;
pub use executor::{SpawnBlocking, ThreadSpawner};
pub use parser_pool::{validate_wasm_grammar, ParserPool, WasmGrammarInfo};
pub use registry::{GrammarRegistry, GrammarSource, GrammarState};

/// Re-exported wasmtime types from the tree-sitter WASM feature, so hosts do
/// not need to depend on a separate (possibly mismatched) wasmtime crate.
pub use tree_sitter::wasmtime;
/// Re-exported for callers that want to build queries or inspect trees.
pub use tree_sitter::{
    InputEdit, Language, Parser, Point, Query, QueryCursor, QueryError, StreamingIterator, Tree,
};
