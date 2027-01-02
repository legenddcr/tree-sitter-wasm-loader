/// Runs blocking grammar loading work away from the caller's thread.
///
/// The loader crate is runtime-agnostic. Integrate your editor's async runtime
/// by implementing this trait, for example with
/// `tokio::task::spawn_blocking`.
///
/// Implementations must eventually run `task` exactly once, or return an error.
/// A spawner that accepts the task and then drops it (for example because the
/// runtime shut down) leaves every caller of [`crate::GrammarRegistry::load`]
/// waiting forever, because the registry has no timeout of its own.
pub trait SpawnBlocking: Send + Sync + 'static {
    /// Spawn `task` on a blocking thread and return once it has been scheduled.
    ///
    /// Returning `Ok(())` promises that `task` will run; return an error if it
    /// cannot be scheduled so waiters fail fast instead of hanging.
    fn spawn_blocking(&self, task: Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>;
}

/// Default spawner that runs each grammar load on a dedicated OS thread.
///
/// Grammar loads are infrequent (once per language per process), so a fresh
/// thread per load keeps the crate free of runtime dependencies.
#[derive(Clone, Copy, Debug, Default)]
pub struct ThreadSpawner;

impl SpawnBlocking for ThreadSpawner {
    fn spawn_blocking(&self, task: Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("tree-sitter-wasm-loader".to_string())
            .spawn(task)
            .map(|_| ())
    }
}
