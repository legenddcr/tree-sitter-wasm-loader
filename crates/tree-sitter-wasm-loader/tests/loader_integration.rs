use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use futures::executor::block_on;
use tree_sitter_wasm_loader::{
    validate_wasm_grammar, GrammarError, GrammarRegistry, GrammarState, InputEdit, Point, Query,
    QueryCursor, SpawnBlocking, StreamingIterator,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixture_path(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join(relative)
}

fn missing_wasm_fixture() -> PathBuf {
    fixture_path("wasm/does-not-exist.wasm")
}

fn wasm_fixture(name: &str) -> PathBuf {
    fixture_path(&format!("wasm/{name}.wasm"))
}

fn json_source() -> &'static str {
    r#"{"editor": "wasm", "languages": [1, 2, true, null]}"#
}

#[test]
fn loads_wasm_json_and_parses_with_queries() -> TestResult {
    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));
    assert_eq!(registry.state("json"), Some(GrammarState::Unloaded));

    let language = block_on(registry.load("json"))?;
    assert!(language.is_wasm());
    assert!(language.abi_version() > 0);
    assert_eq!(registry.state("json"), Some(GrammarState::Loaded));
    assert!(registry.loaded_language("json").is_some());

    let source = json_source();
    let tree = registry.parse(&language, source, None)?;
    assert_eq!(tree.root_node().kind(), "document");
    assert!(!tree.root_node().has_error());
    assert!(tree.root_node().to_sexp().contains("pair"));

    let query_source = fs::read_to_string(fixture_path("queries/json/highlights.scm"))?;
    let query = Query::new(&language, &query_source)?;
    assert!(query.capture_names().contains(&"string"));

    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, tree.root_node(), source.as_bytes());
    let mut capture_count = 0;
    while let Some(query_match) = matches.next() {
        capture_count += query_match.captures().len();
    }
    assert!(capture_count >= 5, "expected highlight captures");

    let info = validate_wasm_grammar("json", &fs::read(wasm_fixture("json"))?)?;
    assert!(info.is_wasm);
    assert_eq!(info.requested_name, "json");
    assert_eq!(info.abi_version, language.abi_version());
    assert_eq!(info.node_kind_count, language.node_kind_count());
    Ok(())
}

#[test]
fn loads_wasm_toml_with_external_scanner() -> TestResult {
    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("toml", wasm_fixture("toml")));
    let language = block_on(registry.load("toml"))?;
    assert!(language.is_wasm());

    let source = "name = \"tree-sitter-wasm\"\n[editor]\nenabled = true\n";
    let tree = registry.parse(&language, source, None)?;
    assert_eq!(tree.root_node().kind(), "document");
    assert!(
        !tree.root_node().has_error(),
        "{}",
        tree.root_node().to_sexp()
    );

    let registry_info = validate_wasm_grammar("toml", &fs::read(wasm_fixture("toml"))?)?;
    assert!(registry_info.is_wasm);
    assert_eq!(registry_info.requested_name, "toml");
    Ok(())
}

#[test]
fn concurrent_loads_share_one_blocking_task() -> TestResult {
    let spawner = Arc::new(GatedSpawner::new());
    let registry = GrammarRegistry::with_spawner(spawner.clone())?;
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));

    let first = registry.load("json");
    spawner.wait_until_started(1);
    let second = registry.load("json");
    assert_eq!(registry.state("json"), Some(GrammarState::Loading));
    assert_eq!(spawner.spawn_count(), 1);

    spawner.open();
    let (first, second) = block_on(futures::future::join(first, second));
    let first = first?;
    let second = second?;
    assert!(first.is_wasm());
    assert_eq!(first, second);

    // The loaded language is cached; no further blocking task is spawned.
    let third = block_on(registry.load("json"))?;
    assert_eq!(third, first);
    assert_eq!(spawner.spawn_count(), 1);
    assert_eq!(registry.revision(), 2);
    Ok(())
}

#[test]
fn removed_while_loading_reports_removed() -> TestResult {
    let spawner = Arc::new(GatedSpawner::new());
    let registry = GrammarRegistry::with_spawner(spawner.clone())?;
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));

    let load = registry.load("json");
    spawner.wait_until_started(1);
    assert!(registry.remove_wasm("json"));
    spawner.open();

    let error = block_on(load).expect_err("load must fail after removal");
    assert!(matches!(error.as_ref(), GrammarError::Removed { .. }));
    assert_eq!(registry.state("json"), None);
    assert_eq!(spawner.spawn_count(), 1);
    Ok(())
}

#[test]
fn stale_load_does_not_overwrite_new_registration() -> TestResult {
    let spawner = Arc::new(GatedSpawner::new());
    let registry = GrammarRegistry::with_spawner(spawner.clone())?;
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));

    let old_load = registry.load("json");
    spawner.wait_until_started(1);

    // Re-register from bytes while the first load is still blocked.
    let bytes: Arc<[u8]> = fs::read(wasm_fixture("json"))?.into();
    assert!(registry.register_wasm_bytes("json", bytes));
    let old_error = block_on(old_load).expect_err("superseded load must fail");
    assert!(matches!(
        old_error.as_ref(),
        GrammarError::Superseded { .. }
    ));
    assert_eq!(registry.state("json"), Some(GrammarState::Unloaded));

    // Unblock the stale loader; its result must be discarded.
    spawner.open();
    let new_language = block_on(registry.load("json"))?;
    assert!(new_language.is_wasm());
    assert_eq!(registry.state("json"), Some(GrammarState::Loaded));
    assert_eq!(spawner.spawn_count(), 2);
    Ok(())
}

#[test]
fn failed_load_is_cached_and_can_be_invalidated() -> TestResult {
    let registry = GrammarRegistry::new()?;
    let missing = missing_wasm_fixture();
    assert!(registry.register_wasm_path("json", &missing));

    let first = block_on(registry.load("json")).expect_err("missing file must fail");
    assert!(matches!(first.as_ref(), GrammarError::Read { .. }));
    assert_eq!(registry.state("json"), Some(GrammarState::Failed));

    let second = block_on(registry.load("json")).expect_err("error is cached");
    assert!(Arc::ptr_eq(&first, &second));

    assert!(registry.invalidate("json"));
    assert_eq!(registry.state("json"), Some(GrammarState::Unloaded));
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));
    let language = block_on(registry.load("json"))?;
    assert!(language.is_wasm());
    Ok(())
}

#[test]
fn invalid_wasm_reports_load_error() -> TestResult {
    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_bytes("broken", Arc::<[u8]>::from(&b"not wasm"[..])));
    let error = block_on(registry.load("broken")).expect_err("invalid wasm must fail");
    assert!(matches!(error.as_ref(), GrammarError::WasmLoad { .. }));
    assert_eq!(registry.state("broken"), Some(GrammarState::Failed));

    let unregistered = block_on(registry.load("nope")).expect_err("unknown grammar must fail");
    assert!(matches!(
        unregistered.as_ref(),
        GrammarError::NotRegistered { .. }
    ));
    Ok(())
}

#[test]
fn native_grammars_win_over_wasm_registrations() -> TestResult {
    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));
    let native_language = block_on(registry.load("json"))?;

    registry.register_native("json", native_language.clone());
    assert_eq!(registry.state("json"), Some(GrammarState::Native));
    assert!(!registry.register_wasm_path("json", fixture_path("wasm/other.wasm")));
    assert_eq!(registry.state("json"), Some(GrammarState::Native));

    let loaded = registry.loaded_language("json").expect("native is loaded");
    assert_eq!(loaded, native_language);
    assert!(!registry.remove_wasm("json"));
    assert_eq!(registry.state("json"), Some(GrammarState::Native));
    assert!(registry.remove("json"));
    assert_eq!(registry.state("json"), None);
    Ok(())
}

#[test]
fn parses_concurrently_across_parser_pool() -> TestResult {
    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));
    let language = block_on(registry.load("json"))?;
    let source = Arc::new(json_source().to_string());

    let mut workers = Vec::new();
    for _ in 0..4 {
        let registry = registry.clone();
        let language = language.clone();
        let source = Arc::clone(&source);
        workers.push(std::thread::spawn(move || {
            for _ in 0..25 {
                let tree = registry.parse(&language, source.as_bytes(), None)?;
                if tree.root_node().has_error() {
                    return Err(GrammarError::ParseReturnedNone);
                }
            }
            Ok::<(), GrammarError>(())
        }));
    }

    for worker in workers {
        worker
            .join()
            .map_err(|_| io::Error::other("parser worker thread panicked"))??;
    }
    Ok(())
}

#[test]
fn incremental_parse_reuses_old_tree() -> TestResult {
    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));
    let language = block_on(registry.load("json"))?;

    let old_source = r#"{"a": 1}"#;
    let mut old_tree = registry.parse(&language, old_source, None)?;
    let new_source = r#"{"a": 1, "b": 2}"#;
    old_tree.edit(&InputEdit {
        start_byte: 7,
        old_end_byte: 7,
        new_end_byte: 15,
        start_position: Point { row: 0, column: 7 },
        old_end_position: Point { row: 0, column: 7 },
        new_end_position: Point { row: 0, column: 15 },
    });
    let new_tree = registry.parse(&language, new_source, Some(&old_tree))?;
    assert!(!new_tree.root_node().has_error());
    assert_eq!(new_tree.root_node().kind(), "document");
    Ok(())
}

#[test]
fn missing_grammar_errors_and_names_are_reported() -> TestResult {
    let registry = GrammarRegistry::new()?;
    assert!(registry.grammar_names().is_empty());
    let error = block_on(registry.load("missing")).expect_err("unregistered grammar must fail");
    assert!(matches!(error.as_ref(), GrammarError::NotRegistered { .. }));
    assert!(registry.grammar_names().is_empty());
    Ok(())
}

#[test]
fn grammar_name_with_nul_is_rejected_without_panicking() -> TestResult {
    let registry = GrammarRegistry::new()?;
    let bytes: Arc<[u8]> = fs::read(wasm_fixture("json"))?.into();
    assert!(registry.register_wasm_bytes("js\0on", Arc::clone(&bytes)));

    let error = block_on(registry.load("js\0on")).expect_err("a NUL name must fail");
    assert!(
        matches!(error.as_ref(), GrammarError::InvalidName { .. }),
        "unexpected error: {error}"
    );
    assert_eq!(registry.state("js\0on"), Some(GrammarState::Failed));

    let validation = validate_wasm_grammar("js\0on", &bytes);
    assert!(
        matches!(validation, Err(GrammarError::InvalidName { .. })),
        "validation must reject NUL names too"
    );
    Ok(())
}

#[test]
fn spawner_failure_fails_waiters_fast() -> TestResult {
    let registry = GrammarRegistry::with_spawner(Arc::new(FailingSpawner))?;
    assert!(registry.register_wasm_path("json", wasm_fixture("json")));

    let error = block_on(registry.load("json")).expect_err("a failed spawn must fail the load");
    assert!(
        matches!(error.as_ref(), GrammarError::Spawn { .. }),
        "unexpected error: {error}"
    );
    assert_eq!(registry.state("json"), Some(GrammarState::Failed));
    Ok(())
}

struct FailingSpawner;

impl SpawnBlocking for FailingSpawner {
    fn spawn_blocking(&self, _task: Box<dyn FnOnce() + Send + 'static>) -> io::Result<()> {
        Err(io::Error::other("no blocking threads available"))
    }
}

#[derive(Default)]
struct GateState {
    started: usize,
    open: bool,
    spawns: usize,
}

struct GatedSpawner {
    state: Arc<(Mutex<GateState>, Condvar)>,
}

impl GatedSpawner {
    fn new() -> Self {
        Self {
            state: Arc::new((Mutex::new(GateState::default()), Condvar::new())),
        }
    }

    fn wait_until_started(&self, count: usize) {
        let (lock, condvar) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while state.started < count {
            state = condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn open(&self) {
        let (lock, condvar) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.open = true;
        condvar.notify_all();
    }

    fn spawn_count(&self) -> usize {
        let (lock, _) = &*self.state;
        lock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .spawns
    }
}

impl SpawnBlocking for GatedSpawner {
    fn spawn_blocking(&self, task: Box<dyn FnOnce() + Send + 'static>) -> io::Result<()> {
        let state = Arc::clone(&self.state);
        std::thread::Builder::new()
            .name("gated-grammar-loader".to_string())
            .spawn(move || {
                {
                    let (lock, condvar) = &*state;
                    let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.started += 1;
                    guard.spawns += 1;
                    condvar.notify_all();
                    while !guard.open {
                        guard = condvar
                            .wait(guard)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                }
                task();
            })
            .map(|_| ())
    }
}

#[test]
fn gated_spawner_reports_spawn_count() {
    let spawner = GatedSpawner::new();
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_clone = Arc::clone(&counter);
    let spawner_ref: &dyn SpawnBlocking = &spawner;
    spawner_ref
        .spawn_blocking(Box::new(move || {
            counter_clone.fetch_add(1, Ordering::SeqCst);
        }))
        .expect("spawn task");
    spawner.wait_until_started(1);
    spawner.open();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while counter.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert_eq!(spawner.spawn_count(), 1);
}

#[allow(dead_code)]
fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn registry_types_are_thread_safe() {
    assert_send_sync::<GrammarRegistry>();
    assert_send_sync::<GrammarError>();
}
