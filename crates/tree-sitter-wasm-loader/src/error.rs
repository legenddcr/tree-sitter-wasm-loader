use std::path::PathBuf;
use std::sync::Arc;

use thiserror::Error;

/// Errors produced by the WASM grammar loader and its parser pool.
#[derive(Debug, Error)]
pub enum GrammarError {
    #[error("grammar `{name}` is not registered")]
    NotRegistered { name: Arc<str> },

    #[error("grammar `{name}` was superseded by a newer registration before it finished loading")]
    Superseded { name: Arc<str> },

    #[error("grammar `{name}` was removed before it finished loading")]
    Removed { name: Arc<str> },

    #[error("the task waiting for grammar `{name}` was cancelled before a result arrived")]
    LoadCancelled { name: Arc<str> },

    #[error("grammar name `{name}` contains a NUL byte, which tree-sitter cannot pass to wasm")]
    InvalidName { name: Arc<str> },

    #[error("loading grammar `{name}` panicked: {message}")]
    LoadTaskFailed { name: Arc<str>, message: String },

    #[error("failed to spawn a blocking task for grammar `{name}`: {source}")]
    Spawn {
        name: Arc<str>,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to read grammar `{name}` from `{path}`: {source}")]
    Read {
        name: Arc<str>,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to create the wasmtime engine: {message}")]
    Engine { message: String },

    #[error("failed to create a tree-sitter wasm store: {source}")]
    WasmStore {
        #[source]
        source: tree_sitter::WasmError,
    },

    #[error("the parser has no wasm store attached")]
    MissingWasmStore,

    #[error("failed to configure the tree-sitter parser: {0}")]
    Language(#[from] tree_sitter::LanguageError),

    #[error("failed to set parser included ranges: {0:?}")]
    IncludedRanges(tree_sitter::IncludedRangesError),

    #[error("failed to load grammar `{name}` from wasm: {source}")]
    WasmLoad {
        name: Arc<str>,
        #[source]
        source: tree_sitter::WasmError,
    },

    #[error("tree-sitter returned no syntax tree")]
    ParseReturnedNone,
}
