# AGENTS.md

This repository is an independent, Agent-friendly Rust workspace for dynamically loading Tree-sitter grammars compiled to WebAssembly. Read `README.md`, `docs/DESIGN.md`, `docs/EDITOR_INTEGRATION.md`, and `docs/BENCHMARK.md` before changing architecture, public APIs, or benchmark methodology.

## Environment and setup

- Rust 1.90+ (developed and tested on macOS arm64 with Rust 1.98.1).
- The `tree-sitter` `wasm` feature builds `wasmtime-c-api-impl`, whose build script needs `cmake` in `PATH`.
- Compiling `.wasm` grammars needs WASI SDK clang (version 34 is what we test with).
- Project-local tools live under `.tools/` (gitignored). Install them with:

  ```bash
  ./scripts/bootstrap-tools.sh
  ```

  This installs CMake 4.1.1 (if `cmake` is not on PATH) and WASI SDK 34. Scripts prepend `.tools/cmake/bin` to `PATH`; interactive `cargo` commands need `PATH="$PWD/.tools/cmake/bin:$PATH"` when cmake is not installed globally.

## Verification commands

Run these before claiming work is done:

```bash
./scripts/test.sh                 # bootstrap check + cargo fmt --check + clippy -D warnings + cargo test --workspace --all-targets
./scripts/build-fixtures.sh       # only when fixture grammar sources/compiler flags changed
cargo run -p tree-sitter-wasm-loader --example minimal_editor
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- --mode all --size-kib 1024 --iterations 20  # when benchmark code or dependencies change
```

Useful narrower commands:

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
REQUIRE_WASI_SDK=1 cargo test --workspace --all-targets
cargo run -p ts-wasm-build -- doctor
cargo run -p ts-wasm-build -- validate --name json --wasm fixtures/wasm/json.wasm
```

`scripts/test.sh` sets `REQUIRE_WASI_SDK=1`, so missing WASI SDK is a test failure there. Plain `cargo test` skips only the SDK-dependent build integration test when no SDK is found; runtime tests use committed `fixtures/wasm/*.wasm` and still must pass.

## Project layout

- `crates/tree-sitter-wasm-loader/`: runtime crate. `src/tree_sitter_wasm_loader.rs` is the library root; modules are `registry.rs`, `parser_pool.rs`, `executor.rs`, `error.rs`. Integration tests in `tests/`, examples in `examples/` (`minimal_editor.rs` and the Native vs WASM `tree_sitter_benchmark.rs`).
- `crates/ts-wasm-build/`: grammar build/validation library and `ts-wasm-build` CLI. Root file is `src/ts_wasm_build.rs`; CLI in `src/main.rs`.
- `fixtures/grammars/{json,toml}/`: upstream grammar sources with license/attribution. Do not hand-edit generated `parser.c` or header files.
- `fixtures/wasm/*.wasm`: prebuilt test fixtures. Regenerate with `./scripts/build-fixtures.sh` after changing grammar sources or compiler flags.
- `fixtures/queries/`: sample Tree-sitter queries for the example and tests.
- `scripts/`: bootstrap, fixture build, and test entry points. Keep them POSIX-friendly bash and deterministic.
- `docs/`: architecture (`DESIGN.md`), external editor integration guide (`EDITOR_INTEGRATION.md`), and benchmark environment/results (`BENCHMARK.md`). Run the benchmark with `--release`; do not record debug-build timings as performance results. When rerunning on a new machine/date, update `BENCHMARK.md` with the date, machine, toolchain, dependency versions, commands, and results.
- `.tools/`: local downloaded tools and archives; never commit. `.gitignore` ignores it.

## Coding rules

- Rust edition 2021, `rust-version = "1.90"`. Workspace forbids `unsafe_code`; do not add `unsafe`.
- Keep the runtime crate free of editor/UI/async-runtime/LSP/extension-framework dependencies. Runtime-specific scheduling goes through `SpawnBlocking`.
- Propagate errors with `Result` and `thiserror`; do not call `unwrap()`/`expect()` in library or CLI production code. Tests may use helper errors; prefer returning `Result` and using `?`. Never silently discard fallible operations with `let _ =`; handle or log them.
- Preserve error context (grammar name, path, underlying source). Do not convert failures into empty/default languages.
- Comments only explain non-obvious *why* (for example ownership/race invariants), not what the code does.
- Use full words for names; avoid abbreviations such as `q` for queue.
- Prefer editing existing files over creating many small modules.
- Public API changes require doc comments and test coverage.
- `README.md` is bilingual (Chinese and English); keep both language sections in sync when updating user-facing docs.
- Project license is Apache-2.0. Fixtures under `fixtures/grammars/` keep their upstream MIT `LICENSE` and provenance `README.md`; do not remove those notices. Implement against public tree-sitter/Wasmtime APIs; do not copy code from GPL or otherwise license-incompatible sources.

## Non-obvious invariants (do not break)

1. **One engine per registry/pool.** Every `WasmStore` must be created from the same `wasmtime::Engine` used to load `Language`s. Do not create ad-hoc engines/stores inside parse paths.
2. **`WasmStore` is single-parser mutable state.** Never share one store between parsers or across concurrent parses. The parser pool moves a parser+store in and out under a short lock.
3. **Always restore the store.** After `take_wasm_store`, restore it with `set_wasm_store` before returning or propagating load errors. A parser returned to the pool without its store is a bug.
4. **Reset parsers.** Reused parsers must be `reset()` and have included ranges cleared before use; cancelled parses retain state otherwise.
5. **Generation check on load completion.** `finish_load` must verify the slot still matches the starting `generation` and is `Loading`; a stale result must never overwrite a newer registration. Waiters must receive `Superseded`/`Removed` when their slot is replaced/removed.
6. **Native precedence.** `register_wasm*` must reject names that already have a native grammar; `remove_wasm` must not remove native grammars.
7. **Export symbol name.** Grammar name must be snake_case and match `tree_sitter_<name>`; the builder validates this and the runtime validator catches mismatches. Names must not contain NUL: the tree-sitter binding calls `CString::new(name).unwrap()`, so `ParserPool::load_language` / `validate_wasm_grammar` must reject NUL before calling it.
8. **Load tasks must never leave waiters hanging.** The load step runs under `catch_unwind` (`run_load_task`) so a panic still reaches `finish_load`; the registry has no timeout, so a `SpawnBlocking` implementation must either run the task or return an error. Any new code in the load path needs the same guarantee.
9. **Build flags are part of the WASM ABI.** Keep `-fPIC -shared -Os`, explicit `-Wl,--export=tree_sitter_<name>`, and `-Wl,--max-memory=4294967296` unless you update tests/docs and understand browser/shared-memory implications.

## Add or update a grammar fixture

1. Put upstream `parser.c`, optional `scanner.c`, and `src/tree_sitter/parser.h` under `fixtures/grammars/<name>/src/`.
2. Add `fixtures/grammars/<name>/LICENSE` and `README.md` recording upstream repo, commit SHA, and license.
3. Grammar name must be snake_case and the exported symbol must be `tree_sitter_<name>`.
4. Run `./scripts/build-fixtures.sh` (it currently builds `json` and `toml`; extend the script or invoke `cargo run -p ts-wasm-build -- build ...` for a new one).
5. Add/adjust runtime tests and update `fixtures/wasm/<name>.wasm` if it is meant to be an offline fixture.

C++ scanners (`scanner.cc` / `scanner.cpp`) are intentionally rejected by the builder with an actionable error; if you implement support, test it with a real C++ scanner fixture before updating docs.

## Workflow hints

- Runtime behavior changes: update `registry.rs` / `parser_pool.rs`, add integration tests in `loader_integration.rs` (concurrency, removal/supersede, failure caching, native precedence, parser reuse/incremental parsing).
- Builder changes: update `ts_wasm_build.rs`, add tests in `build_integration.rs`; then run `./scripts/build-fixtures.sh` and re-verify prebuilt fixtures load.
- Docs/API drift: update `README.md` (Chinese and English sections), `docs/DESIGN.md`, `docs/EDITOR_INTEGRATION.md`, `docs/BENCHMARK.md` when relevant, and doc comments together.
- If a test involving the gated spawner needs to observe in-flight loading, use the `GatedSpawner` pattern in `loader_integration.rs` rather than sleeps.
- Dependency changes: `Cargo.lock` is committed; verify `cargo test --workspace --all-targets --locked` works.
