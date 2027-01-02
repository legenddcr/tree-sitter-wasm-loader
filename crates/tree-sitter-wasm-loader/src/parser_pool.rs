use std::sync::Arc;

use parking_lot::Mutex;
use tree_sitter::wasmtime;
use tree_sitter::{Language, Parser, Tree, WasmStore};

use crate::error::GrammarError;

/// Upper bound on idle parsers kept alive by the pool.
const MAX_POOLED_PARSERS: usize = 16;

/// A pool of tree-sitter parsers, each owning its own [`WasmStore`].
///
/// A [`WasmStore`] is mutable and can only be used by one parser at a time.
/// The pool therefore moves a parser (and its store) out to one caller at a
/// time and returns it when the call finishes. Parsing itself happens outside
/// the pool lock, so independent parses can run concurrently.
///
/// All stores are created from the same [`wasmtime::Engine`] used to load
/// languages, which is required because a loaded [`Language`] holds a compiled
/// module tied to that engine.
pub struct ParserPool {
    engine: wasmtime::Engine,
    parsers: Mutex<Vec<Parser>>,
}

impl ParserPool {
    /// Create a pool whose wasm stores all use `engine`.
    pub fn new(engine: wasmtime::Engine) -> Self {
        Self {
            engine,
            parsers: Mutex::new(Vec::new()),
        }
    }

    /// The engine shared by every parser store in this pool.
    pub fn engine(&self) -> &wasmtime::Engine {
        &self.engine
    }

    /// Borrow a parser from the pool and run `f` with it.
    ///
    /// The parser is reset before use and always returned to the pool after
    /// `f` finishes, including when `f` returns an error. It has no language
    /// assigned; call [`Parser::set_language`] inside `f`.
    pub fn with_parser<R>(
        &self,
        f: impl FnOnce(&mut Parser) -> Result<R, GrammarError>,
    ) -> Result<R, GrammarError> {
        let mut parser = self.checkout()?;
        let result = f(&mut parser);
        self.checkin(parser);
        result
    }

    /// Load a tree-sitter [`Language`] from WASM bytes.
    ///
    /// The language outlives the temporary store used to compile it: the
    /// returned handle owns a reference-counted compiled module, and each
    /// parser store instantiates it on demand during parsing.
    ///
    /// `grammar_name` must match the module's `tree_sitter_<name>` export and
    /// must not contain NUL bytes (tree-sitter passes it to wasm as a C
    /// string).
    pub fn load_language(
        &self,
        grammar_name: &str,
        wasm_bytes: &[u8],
    ) -> Result<Language, GrammarError> {
        validate_name(grammar_name)?;

        let mut parser = self.checkout()?;

        let mut store = match parser.take_wasm_store() {
            Some(store) => store,
            None => {
                self.checkin(parser);
                return Err(GrammarError::MissingWasmStore);
            }
        };

        let result = store.load_language(grammar_name, wasm_bytes);

        // Restore the store before handling the load result: the parser must
        // never be returned to the pool without its wasm store.
        if let Err(error) = parser.set_wasm_store(store) {
            // The parser is unusable; drop it instead of returning it.
            return Err(GrammarError::Language(error));
        }
        self.checkin(parser);

        result.map_err(|source| GrammarError::WasmLoad {
            name: Arc::from(grammar_name),
            source,
        })
    }

    /// Parse UTF-8 source bytes with `language`.
    ///
    /// For incremental parsing pass the previous tree as `old_tree`.
    pub fn parse(
        &self,
        language: &Language,
        text: impl AsRef<[u8]>,
        old_tree: Option<&Tree>,
    ) -> Result<Tree, GrammarError> {
        let text = text.as_ref();
        self.with_parser(|parser| {
            parser.set_language(language)?;
            parser
                .parse(text, old_tree)
                .ok_or(GrammarError::ParseReturnedNone)
        })
    }

    fn checkout(&self) -> Result<Parser, GrammarError> {
        let parser = match self.parsers.lock().pop() {
            Some(mut parser) => {
                // Cancellation paths in tree-sitter leave partial parse state
                // on the parser. Reset it and clear any included ranges before
                // handing it to the next caller.
                parser.reset();
                if let Err(error) = parser.set_included_ranges(&[]) {
                    return Err(GrammarError::IncludedRanges(error));
                }
                parser
            }
            None => {
                let mut parser = Parser::new();
                let store = WasmStore::new(&self.engine)
                    .map_err(|source| GrammarError::WasmStore { source })?;
                parser.set_wasm_store(store)?;
                parser
            }
        };
        Ok(parser)
    }

    fn checkin(&self, parser: Parser) {
        let mut parsers = self.parsers.lock();
        if parsers.len() < MAX_POOLED_PARSERS {
            parsers.push(parser);
        }
    }
}

/// Metadata reported by [`validate_wasm_grammar`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmGrammarInfo {
    /// The name that was passed to [`validate_wasm_grammar`].
    pub requested_name: String,
    /// The grammar's self-reported name, or `None` for grammars generated with
    /// a tree-sitter ABI that predates the language name field.
    pub reported_name: Option<String>,
    /// Whether the module was loaded through the wasm path.
    pub is_wasm: bool,
    /// The tree-sitter language ABI version of the module.
    pub abi_version: usize,
    /// Number of distinct node kinds in the grammar.
    pub node_kind_count: usize,
}

/// Load a grammar from WASM bytes in a throwaway engine/store to validate it.
///
/// This is used by the build CLI and by editors before publishing or
/// installing a grammar. It checks that the module compiles, links against
/// tree-sitter's WASM runtime, and exports the expected
/// `tree_sitter_<grammar_name>` entry point.
///
/// Creating an engine and compiling a module is not cheap, so this is meant for
/// install/build paths rather than hot loops.
pub fn validate_wasm_grammar(
    grammar_name: &str,
    wasm_bytes: &[u8],
) -> Result<WasmGrammarInfo, GrammarError> {
    validate_name(grammar_name)?;

    let engine = create_engine()?;
    let mut store = WasmStore::new(&engine).map_err(|source| GrammarError::WasmStore { source })?;
    let language = store
        .load_language(grammar_name, wasm_bytes)
        .map_err(|source| GrammarError::WasmLoad {
            name: Arc::from(grammar_name),
            source,
        })?;

    let info = WasmGrammarInfo {
        requested_name: grammar_name.to_string(),
        reported_name: language.name().map(ToOwned::to_owned),
        is_wasm: language.is_wasm(),
        abi_version: language.abi_version(),
        node_kind_count: language.node_kind_count(),
    };
    Ok(info)
}

fn validate_name(grammar_name: &str) -> Result<(), GrammarError> {
    if grammar_name.contains('\0') {
        return Err(GrammarError::InvalidName {
            name: Arc::from(grammar_name),
        });
    }
    Ok(())
}

pub(crate) fn create_engine() -> Result<wasmtime::Engine, GrammarError> {
    wasmtime::Engine::new(&wasmtime::Config::new()).map_err(|error| GrammarError::Engine {
        message: error.to_string(),
    })
}
