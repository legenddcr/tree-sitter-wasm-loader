use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use futures::channel::oneshot;
use parking_lot::RwLock;
use tree_sitter::wasmtime;
use tree_sitter::{Language, Parser, Tree};

use crate::error::GrammarError;
use crate::executor::{SpawnBlocking, ThreadSpawner};
use crate::parser_pool::{create_engine, ParserPool};

type LoadResult = Result<Language, Arc<GrammarError>>;
type LoadSender = oneshot::Sender<LoadResult>;

/// Where a WASM grammar comes from.
#[derive(Clone, Debug)]
pub enum GrammarSource {
    /// A `.wasm` file on disk. It is only read when the grammar is first loaded.
    Path(PathBuf),
    /// WASM bytes already in memory, useful for embedded or bundled grammars.
    Bytes(Arc<[u8]>),
}

/// Coarse lifecycle state of a grammar in the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrammarState {
    /// A natively linked grammar. It always wins over WASM grammars with the
    /// same name.
    Native,
    /// Registered with a WASM source but not loaded yet.
    Unloaded,
    /// Loading is in progress; concurrent callers wait for the same load.
    Loading,
    /// The loaded language is cached and ready for queries/parsing.
    Loaded,
    /// The last load failed. The error is cached until re-registered or
    /// invalidated.
    Failed,
}

#[derive(Clone, Debug)]
struct SlotData {
    source: GrammarSource,
    generation: u64,
}

enum GrammarSlot {
    Native(Language),
    Unloaded(SlotData),
    Loading {
        data: SlotData,
        waiters: Vec<LoadSender>,
    },
    Loaded {
        data: SlotData,
        language: Language,
    },
    Failed {
        data: SlotData,
        error: Arc<GrammarError>,
    },
}

impl GrammarSlot {
    fn state(&self) -> GrammarState {
        match self {
            Self::Native(_) => GrammarState::Native,
            Self::Unloaded(_) => GrammarState::Unloaded,
            Self::Loading { .. } => GrammarState::Loading,
            Self::Loaded { .. } => GrammarState::Loaded,
            Self::Failed { .. } => GrammarState::Failed,
        }
    }

    fn generation(&self) -> Option<u64> {
        match self {
            Self::Native(_) => None,
            Self::Unloaded(data)
            | Self::Loading { data, .. }
            | Self::Loaded { data, .. }
            | Self::Failed { data, .. } => Some(data.generation),
        }
    }

    fn into_waiters(self) -> Option<Vec<LoadSender>> {
        match self {
            Self::Loading { waiters, .. } => Some(waiters),
            _ => None,
        }
    }
}

#[derive(Default)]
struct RegistryState {
    grammars: HashMap<Arc<str>, GrammarSlot>,
    next_generation: u64,
    revision: u64,
}

impl RegistryState {
    fn next_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        generation
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

struct RegistryInner {
    parser_pool: ParserPool,
    state: RwLock<RegistryState>,
    spawner: Arc<dyn SpawnBlocking>,
}

impl RegistryInner {
    fn finish_load(
        &self,
        name: &Arc<str>,
        generation: u64,
        result: Result<Language, GrammarError>,
    ) {
        let (waiters, shared_result) = {
            let mut state = self.state.write();
            let Some(old_slot) = state.grammars.remove(name.as_ref()) else {
                log::debug!("grammar `{name}` was removed while loading; result discarded");
                return;
            };
            let (data, waiters) = match old_slot {
                GrammarSlot::Loading { data, waiters } if data.generation == generation => {
                    (data, waiters)
                }
                other => {
                    let current_generation = other.generation();
                    state.grammars.insert(Arc::clone(name), other);
                    log::debug!(
                        "discarding stale load result for grammar `{name}` \
                         (finished generation {generation}, current {current_generation:?})"
                    );
                    return;
                }
            };

            let shared_result = match result {
                Ok(language) => {
                    state.grammars.insert(
                        Arc::clone(name),
                        GrammarSlot::Loaded {
                            data,
                            language: language.clone(),
                        },
                    );
                    Ok(language)
                }
                Err(error) => {
                    let error = Arc::new(error);
                    state.grammars.insert(
                        Arc::clone(name),
                        GrammarSlot::Failed {
                            data,
                            error: error.clone(),
                        },
                    );
                    Err(error)
                }
            };
            state.bump_revision();
            (waiters, shared_result)
        };

        notify_waiters(waiters, &shared_result);
    }
}

/// Lazily loads Tree-sitter grammars compiled to WebAssembly.
///
/// The registry is cheap to clone and safe to share across threads. Loading is
/// deduplicated: concurrent calls for the same grammar share one blocking load
/// task, and subsequent calls return the cached [`Language`].
///
/// ```no_run
/// use tree_sitter_wasm_loader::GrammarRegistry;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let registry = GrammarRegistry::new()?;
/// assert!(registry.register_wasm_path("json", "/path/to/json.wasm"));
/// let language = futures::executor::block_on(registry.load("json"))?;
/// let tree = registry.parse(&language, r#"{"ok": true}"#, None)?;
/// assert_eq!(tree.root_node().kind(), "document");
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct GrammarRegistry {
    inner: Arc<RegistryInner>,
}

impl GrammarRegistry {
    /// Create a registry with a default wasmtime engine and thread spawner.
    pub fn new() -> Result<Self, GrammarError> {
        Self::with_spawner(Arc::new(ThreadSpawner))
    }

    /// Create a registry with a custom blocking-task spawner.
    ///
    /// Editors that already use tokio or smol should implement
    /// [`SpawnBlocking`] in terms of their runtime's `spawn_blocking`.
    pub fn with_spawner(spawner: Arc<dyn SpawnBlocking>) -> Result<Self, GrammarError> {
        let engine = create_engine()?;
        Ok(Self::with_engine(engine, spawner))
    }

    /// Create a registry using an existing wasmtime engine.
    ///
    /// Every wasm store created by this registry uses this engine. If you also
    /// use wasmtime elsewhere, make sure the tree-sitter wasmtime version
    /// matches the one this crate links against.
    pub fn with_engine(engine: wasmtime::Engine, spawner: Arc<dyn SpawnBlocking>) -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                parser_pool: ParserPool::new(engine),
                state: RwLock::new(RegistryState::default()),
                spawner,
            }),
        }
    }

    /// The wasmtime engine shared by all parser stores in this registry.
    pub fn engine(&self) -> &wasmtime::Engine {
        self.inner.parser_pool.engine()
    }

    /// Access the underlying parser pool for custom parsing strategies.
    pub fn parser_pool(&self) -> &ParserPool {
        &self.inner.parser_pool
    }

    /// Register a natively linked grammar.
    ///
    /// Native grammars take precedence over WASM grammars with the same name.
    /// Registering a native grammar replaces any existing slot and resolves
    /// in-flight WASM waiters with [`GrammarError::Superseded`].
    pub fn register_native(&self, name: impl Into<Arc<str>>, language: Language) {
        let name = name.into();
        let mut state = self.inner.state.write();
        state.next_generation();
        let old = state
            .grammars
            .insert(name.clone(), GrammarSlot::Native(language));
        drop(state);

        if let Some(waiters) = old.and_then(GrammarSlot::into_waiters) {
            notify_waiters(waiters, &Err(Arc::new(GrammarError::Superseded { name })));
        }
    }

    /// Register a WASM grammar from a source.
    ///
    /// Returns `false` without changing anything if a native grammar with the
    /// same name is already registered.
    ///
    /// Registration does not read or validate the module. `name` must match the
    /// module's `tree_sitter_<name>` export and must not contain NUL bytes;
    /// violations surface as [`GrammarError::WasmLoad`] or
    /// [`GrammarError::InvalidName`] when the grammar is first loaded.
    #[must_use]
    pub fn register_wasm(&self, name: impl Into<Arc<str>>, source: GrammarSource) -> bool {
        let name = name.into();
        let mut state = self.inner.state.write();
        if matches!(state.grammars.get(&name), Some(GrammarSlot::Native(_))) {
            log::warn!(
                "ignoring wasm grammar `{name}`: a native grammar with the same name is registered"
            );
            return false;
        }

        let generation = state.next_generation();
        let old = state.grammars.insert(
            name.clone(),
            GrammarSlot::Unloaded(SlotData { source, generation }),
        );
        drop(state);

        if let Some(waiters) = old.and_then(GrammarSlot::into_waiters) {
            notify_waiters(waiters, &Err(Arc::new(GrammarError::Superseded { name })));
        }
        true
    }

    /// Register a WASM grammar that is lazily read from `path`.
    #[must_use]
    pub fn register_wasm_path(&self, name: impl Into<Arc<str>>, path: impl Into<PathBuf>) -> bool {
        self.register_wasm(name, GrammarSource::Path(path.into()))
    }

    /// Register a WASM grammar from bytes already in memory.
    ///
    /// The bytes are retained so the grammar can be reloaded after
    /// [`GrammarRegistry::invalidate`].
    #[must_use]
    pub fn register_wasm_bytes(
        &self,
        name: impl Into<Arc<str>>,
        bytes: impl Into<Arc<[u8]>>,
    ) -> bool {
        self.register_wasm(name, GrammarSource::Bytes(bytes.into()))
    }

    /// Remove a WASM grammar, leaving native grammars untouched.
    ///
    /// Returns `true` if a WASM grammar was removed. In-flight waiters fail
    /// with [`GrammarError::Removed`].
    #[must_use]
    pub fn remove_wasm(&self, name: &str) -> bool {
        self.remove_internal(name, true)
    }

    /// Remove any grammar, including native ones.
    ///
    /// Returns `true` if a grammar was removed. In-flight waiters fail with
    /// [`GrammarError::Removed`].
    #[must_use]
    pub fn remove(&self, name: &str) -> bool {
        self.remove_internal(name, false)
    }

    /// Clear a cached failed or loaded state so the source can be retried.
    ///
    /// Returns `true` if the grammar was in a loaded/failed state and was
    /// reset to [`GrammarState::Unloaded`].
    ///
    /// This only affects future [`GrammarRegistry::load`] calls. [`Language`]
    /// handles already handed out stay valid, as do trees and queries built
    /// from them.
    #[must_use]
    pub fn invalidate(&self, name: &str) -> bool {
        let mut state = self.inner.state.write();
        let data = {
            let Some(slot) = state.grammars.get(name) else {
                return false;
            };
            match slot {
                GrammarSlot::Loaded { data, .. } | GrammarSlot::Failed { data, .. } => {
                    data.source.clone()
                }
                _ => return false,
            }
        };
        let generation = state.next_generation();
        state.grammars.insert(
            Arc::from(name),
            GrammarSlot::Unloaded(SlotData {
                source: data,
                generation,
            }),
        );
        true
    }

    /// Start loading `name` if needed and return a future for the result.
    ///
    /// Loading starts eagerly when this method is called; the returned future
    /// only waits for the result. Dropping the future does not cancel the load
    /// or evict an already cached language.
    pub fn load(
        &self,
        name: impl Into<Arc<str>>,
    ) -> impl Future<Output = Result<Language, Arc<GrammarError>>> + Send + 'static {
        let name = name.into();
        let receiver = self.begin_load(name.clone());
        async move {
            match receiver.await {
                Ok(result) => result,
                Err(_) => Err(Arc::new(GrammarError::LoadCancelled { name })),
            }
        }
    }

    /// Return the cached language if it is loaded (or native).
    pub fn loaded_language(&self, name: &str) -> Option<Language> {
        let state = self.inner.state.read();
        match state.grammars.get(name) {
            Some(GrammarSlot::Native(language) | GrammarSlot::Loaded { language, .. }) => {
                Some(language.clone())
            }
            _ => None,
        }
    }

    /// Look up the current lifecycle state of a grammar.
    pub fn state(&self, name: &str) -> Option<GrammarState> {
        let state = self.inner.state.read();
        state.grammars.get(name).map(GrammarSlot::state)
    }

    /// Names of all registered grammars, sorted alphabetically.
    pub fn grammar_names(&self) -> Vec<Arc<str>> {
        let state = self.inner.state.read();
        let mut names = state.grammars.keys().cloned().collect::<Vec<_>>();
        names.sort_unstable();
        names
    }

    /// Monotonic revision that changes on registration, removal, invalidation,
    /// and load completion. Useful for diagnostics and UI refreshes.
    pub fn revision(&self) -> u64 {
        self.inner.state.read().revision
    }

    /// Parse source with `language` using a parser from the pool.
    pub fn parse(
        &self,
        language: &Language,
        text: impl AsRef<[u8]>,
        old_tree: Option<&Tree>,
    ) -> Result<Tree, GrammarError> {
        self.inner.parser_pool.parse(language, text, old_tree)
    }

    /// Borrow a parser with its wasm store for custom parse options.
    pub fn with_parser<R>(
        &self,
        f: impl FnOnce(&mut Parser) -> Result<R, GrammarError>,
    ) -> Result<R, GrammarError> {
        self.inner.parser_pool.with_parser(f)
    }

    fn begin_load(&self, name: Arc<str>) -> oneshot::Receiver<LoadResult> {
        let (sender, receiver) = oneshot::channel();
        let start_data = {
            let mut state = self.inner.state.write();
            let Some(slot) = state.grammars.get_mut(&name) else {
                notify_one(sender, Err(Arc::new(GrammarError::NotRegistered { name })));
                return receiver;
            };
            match slot {
                GrammarSlot::Native(language) | GrammarSlot::Loaded { language, .. } => {
                    notify_one(sender, Ok(language.clone()));
                    None
                }
                GrammarSlot::Failed { error, .. } => {
                    notify_one(sender, Err(error.clone()));
                    None
                }
                GrammarSlot::Loading { waiters, .. } => {
                    waiters.push(sender);
                    None
                }
                GrammarSlot::Unloaded(data) => {
                    let data = data.clone();
                    *slot = GrammarSlot::Loading {
                        data: data.clone(),
                        waiters: vec![sender],
                    };
                    Some(data)
                }
            }
        };

        if let Some(data) = start_data {
            self.spawn_load(name, data);
        }
        receiver
    }

    fn spawn_load(&self, name: Arc<str>, data: SlotData) {
        let inner = Arc::clone(&self.inner);
        let task_name = Arc::clone(&name);
        let generation = data.generation;
        let task = Box::new(move || {
            let result = run_load_task(&task_name, || {
                load_source(&inner.parser_pool, &task_name, &data.source)
            });
            inner.finish_load(&task_name, generation, result);
        });

        if let Err(source) = self.inner.spawner.spawn_blocking(task) {
            self.inner.finish_load(
                &name,
                generation,
                Err(GrammarError::Spawn {
                    name: name.clone(),
                    source,
                }),
            );
        }
    }

    fn remove_internal(&self, name: &str, wasm_only: bool) -> bool {
        let mut state = self.inner.state.write();
        if wasm_only && matches!(state.grammars.get(name), Some(GrammarSlot::Native(_))) {
            return false;
        }
        let Some(slot) = state.grammars.remove(name) else {
            return false;
        };
        state.bump_revision();
        drop(state);

        if let Some(waiters) = slot.into_waiters() {
            notify_waiters(
                waiters,
                &Err(Arc::new(GrammarError::Removed {
                    name: Arc::from(name),
                })),
            );
        }
        true
    }
}

fn load_source(
    parser_pool: &ParserPool,
    name: &Arc<str>,
    source: &GrammarSource,
) -> Result<Language, GrammarError> {
    match source {
        GrammarSource::Path(path) => {
            let bytes = std::fs::read(path).map_err(|source| GrammarError::Read {
                name: Arc::clone(name),
                path: path.clone(),
                source,
            })?;
            parser_pool.load_language(name.as_ref(), &bytes)
        }
        GrammarSource::Bytes(bytes) => parser_pool.load_language(name.as_ref(), bytes),
    }
}

/// Run a load step, converting a panic into [`GrammarError::LoadTaskFailed`].
///
/// A panic inside the load task would otherwise kill the thread before
/// `finish_load` runs, leaving the slot in `Loading` with live waiters that
/// nothing can ever resolve.
fn run_load_task(
    name: &Arc<str>,
    load: impl FnOnce() -> Result<Language, GrammarError>,
) -> Result<Language, GrammarError> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(load)) {
        Ok(result) => result,
        Err(payload) => Err(GrammarError::LoadTaskFailed {
            name: Arc::clone(name),
            message: panic_payload_message(payload.as_ref()),
        }),
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

fn notify_one(sender: LoadSender, result: LoadResult) {
    if sender.send(result).is_err() {
        log::debug!("a grammar load waiter was dropped before receiving its result");
    }
}

fn notify_waiters(waiters: Vec<LoadSender>, result: &LoadResult) {
    for sender in waiters {
        if sender.send(result.clone()).is_err() {
            log::debug!("a grammar load waiter was dropped before receiving its result");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_task_panic_becomes_an_error() {
        let name: Arc<str> = Arc::from("boom");
        let result = run_load_task(&name, || -> Result<Language, GrammarError> {
            panic!("grammar exploded")
        });
        let error = result.expect_err("a panicking load task must become an error");
        assert!(
            matches!(
                &error,
                GrammarError::LoadTaskFailed { name, message }
                    if name.as_ref() == "boom" && message.contains("grammar exploded")
            ),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn panic_payload_message_handles_owned_strings() {
        let payload = std::panic::catch_unwind(|| std::panic::panic_any(String::from("owned")))
            .expect_err("the closure must panic");
        assert_eq!(panic_payload_message(payload.as_ref()), "owned");
    }
}
