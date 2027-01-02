# tree-sitter-wasm-loader

[中文](#中文) | [English](#english)

## 中文

一个独立、运行时可插拔的 Tree-sitter WASM 语法加载器，面向需要“按语言动态加载 Tree-sitter grammar”的编辑器项目。项目基于 tree-sitter 与 Wasmtime 的公开 API 独立实现，采用宿主原生 Rust + WebAssembly grammar 的混合解析架构：

- 宿主程序保持原生 Rust 运行；
- 每种语言的 Tree-sitter grammar（`parser.c` / `scanner.c`）用 WASI SDK clang 编译成 `.wasm`；
- 运行时按需加载 grammar，缓存 `tree_sitter::Language`，并管理每个 parser 私有的 `WasmStore`；
- 语法树构建、查询（`.scm`）编译和执行仍在宿主程序中原生完成。

详细背景与设计见 [docs/DESIGN.md](docs/DESIGN.md)，接入自己的编辑器见 [docs/EDITOR_INTEGRATION.md](docs/EDITOR_INTEGRATION.md)，Agent 工作流见 [AGENTS.md](AGENTS.md)。

### 特性

- **按语言懒加载**：注册 grammar 名字到 `.wasm` 路径（或内存中的 bytes），第一次 `load()` 才读取和编译。
- **并发去重**：同一 grammar 的并发加载共享一个阻塞任务，只加载一次。
- **生命周期管理**：支持 native grammar 优先、热替换、卸载、失败缓存与 `invalidate` 重试。
- **代际保护**：加载过程中 grammar 被重新注册时，旧加载结果不会覆盖新注册，避免重载时的竞态。
- **线程安全的 parser 池**：每个 `Parser` 拥有自己的 `WasmStore`，解析在锁外进行；所有 store 共享同一个 `wasmtime::Engine`。
- **运行时无关**：通过 `SpawnBlocking` trait 注入阻塞任务调度，不绑定 tokio/smol 等具体运行时或 UI 框架。
- **独立构建工具**：`ts-wasm-build` CLI（库 + 可执行文件）负责 WASI SDK 发现、clang 编译、增量检查、原子写入和 WASM 校验。
- **可实际验证**：仓库内置 JSON 和 TOML（带 external scanner）语法 fixture，测试覆盖加载、解析、查询、并发、错误缓存、热替换和构建。

### 项目结构

```text
crates/
  tree-sitter-wasm-loader/   运行时 crate：GrammarRegistry、ParserPool、SpawnBlocking
  ts-wasm-build/             构建工具 crate：clang 调用、WASI SDK 发现、CLI、校验
fixtures/
  grammars/json|toml/        语法 C 源码（带上游 commit 记录和 LICENSE）
  wasm/                      预编译 fixture，离线测试直接使用
  queries/json/              示例 highlights.scm
scripts/
  bootstrap-tools.sh         安装项目本地 cmake（如缺失）与 WASI SDK
  bootstrap-wasi-sdk.sh
  bootstrap-cmake.sh
  build-fixtures.sh          重新编译 fixtures/wasm/*.wasm
  test.sh                    格式化检查 + clippy + cargo test
docs/
  DESIGN.md                  架构、并发模型与设计决策
  EDITOR_INTEGRATION.md      外部编辑器集成方案、异步适配、热重载、构建流水线
  BENCHMARK.md               Native vs WASM 基准测试环境、方法与结果记录
examples/                    最小编辑器示例和 Native/WASM 基准测试（在运行时 crate 的 examples/ 下）
```

### 要求

- Rust 1.90+（测试环境为 macOS arm64，Rust 1.98.1）
- `cmake`：`tree-sitter` 的 `wasm` feature 通过 `wasmtime-c-api-impl` 构建时需要；仓库脚本可自动安装到 `.tools/`。
- WASI SDK：编译 `.wasm` grammar 时需要；`scripts/bootstrap-wasi-sdk.sh` 会安装 WASI SDK 34 到 `.tools/wasi-sdk`。
- 运行测试时如果已经提交了预编译 fixture，不安装 WASI SDK 也能跑运行时测试；`scripts/test.sh` 和 `REQUIRE_WASI_SDK=1` 会强制验证完整构建链。

### 快速开始

```bash
# 1. 安装构建工具到项目本地 .tools/（cmake + wasi-sdk 34）
./scripts/bootstrap-tools.sh

# 2. 运行完整检查：fmt + clippy + tests
./scripts/test.sh

# 也可以直接使用 cargo（先确保 cmake 在 PATH 中）
cargo test --workspace --all-targets

# 3. 运行最小编辑器示例：加载 json.wasm、解析并执行 highlights 查询
cargo run -p tree-sitter-wasm-loader --example minimal_editor

# 4. 编译一个 grammar 为 wasm
cargo run -p ts-wasm-build -- build \
  --name json \
  --source fixtures/grammars/json/src \
  --output fixtures/wasm/json.wasm \
  --force

# 5. 校验一个 wasm grammar
cargo run -p ts-wasm-build -- validate \
  --name json \
  --wasm fixtures/wasm/json.wasm

# 6. 查看解析到的 WASI SDK / clang 版本
cargo run -p ts-wasm-build -- doctor
```

Makefile 提供等价入口：`make bootstrap`、`make test`、`make check`、`make fixtures`、`make demo`、`make bench`。

### 基准测试：Native vs WASM

`crates/tree-sitter-wasm-loader/examples/tree_sitter_benchmark.rs` 对比原生 JSON/TOML grammar 与仓库内 `fixtures/wasm/*.wasm` 的性能：

```bash
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark

# 指定模式、输入大小和迭代次数
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- \
  --mode all --size-kib 1024 --iterations 20

# 分开运行 native / wasm 模式，便于单独观察进程 RSS
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- --mode native
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- --mode wasm
```

测量内容：

- WASM grammar 首次加载耗时
- JSON/TOML 全量解析平均耗时、最佳耗时和吞吐
- 在固定位置插入空格后的增量解析耗时
- JSON `highlights.scm` 的 Query 执行耗时
- 进程 RSS 检查点（Linux 读取 `/proc/self/status`，其他 Unix 使用 `ps`，不可用时显示 unavailable）

Native grammar 来自 `tree-sitter-json` 和 `tree-sitter-toml-ng` 两个 dev-dependencies；WASM 使用已提交的 fixture，不依赖 WASI SDK。建议使用 `--release` 获取有意义的性能数字；结果受 grammar、输入形态、机器和构建配置影响，仅作为量级参考，不应当作固定阈值写入 CI。最近一次测试的日期、机器环境和完整结果见 [docs/BENCHMARK.md](docs/BENCHMARK.md)。

### 库用法速览

```rust
use tree_sitter_wasm_loader::GrammarRegistry;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("json", "/path/to/grammars/json.wasm"));

    let language = futures::executor::block_on(registry.load("json"))?;
    let tree = registry.parse(&language, r#"{"ok": true}"#, None)?;
    assert_eq!(tree.root_node().kind(), "document");
    Ok(())
}
```

在自己的 tokio/smol 编辑器中实现 `SpawnBlocking` 即可把加载任务接入已有运行时，详见 [docs/EDITOR_INTEGRATION.md](docs/EDITOR_INTEGRATION.md)。

### 构建约束

- grammar 名字必须是 snake_case：`[a-z_][a-z0-9_]*`，因为 WASM 模块入口符号是 `tree_sitter_<name>`。
- 当前 builder 支持 `parser.c` + 可选 `scanner.c`；遇到 `scanner.cc` / `scanner.cpp` 会返回明确错误。如有需要可在 builder 中扩展 C++ scanner 支持。
- 所有 `WasmStore` 必须来自同一个 `wasmtime::Engine`；本库把 engine 封装在 `GrammarRegistry` / `ParserPool` 内统一管理。
- 运行时 crate 不包含 extension manifest、git 下载、HTTP、LSP 或 UI 逻辑；这些应留在宿主编辑器或单独的扩展管理 crate 中。

### 参考

- [Tree-sitter 文档](https://tree-sitter.github.io/tree-sitter/)
- [Tree-sitter WASM 绑定与运行时实现](https://github.com/tree-sitter/tree-sitter/tree/master/lib)
- [Wasmtime 文档](https://docs.wasmtime.dev/)

### License

本项目使用 [Apache License 2.0](LICENSE)。

内置语法 fixture（`fixtures/grammars/json`、`fixtures/grammars/toml`）来自 tree-sitter 上游 grammar，遵循各自目录下的 MIT License，来源与提交记录见 `fixtures/grammars/*/README.md`。

## English

An independent, runtime-pluggable Tree-sitter WASM grammar loader for editors that need to load Tree-sitter grammars dynamically per language. It is independently implemented on the public APIs of tree-sitter and Wasmtime, using a hybrid architecture with a native Rust host and WebAssembly grammars:

- The host program remains native Rust;
- Each language's Tree-sitter grammar (`parser.c` / `scanner.c`) is compiled to `.wasm` with WASI SDK clang;
- The runtime loads grammars on demand, caches `tree_sitter::Language`, and manages a private `WasmStore` per parser;
- Syntax tree construction and query (`.scm`) compilation/execution remain native in the host.

See [docs/DESIGN.md](docs/DESIGN.md) for design details, [docs/EDITOR_INTEGRATION.md](docs/EDITOR_INTEGRATION.md) for editor integration, and [AGENTS.md](AGENTS.md) for the agent workflow.

### Features

- **Lazy per-language loading**: register a grammar name with a `.wasm` path (or in-memory bytes); the file is read and compiled only on the first `load()`.
- **Concurrent load deduplication**: concurrent loads for the same grammar share one blocking task and load only once.
- **Lifecycle management**: native grammar precedence, hot replacement, removal, failure caching, and `invalidate` retries.
- **Generation protection**: when a grammar is re-registered during loading, stale results never overwrite the newer registration, avoiding reload races.
- **Thread-safe parser pool**: every `Parser` owns its own `WasmStore`; parsing happens outside the lock and all stores share one `wasmtime::Engine`.
- **Runtime-agnostic**: blocking task scheduling is injected through the `SpawnBlocking` trait, with no dependency on tokio/smol or a specific UI framework.
- **Standalone build tool**: the `ts-wasm-build` CLI (library + binary) handles WASI SDK discovery, clang compilation, incremental checks, atomic writes, and WASM validation.
- **Verifiable**: bundled JSON and TOML (with an external scanner) grammar fixtures; tests cover loading, parsing, queries, concurrency, error caching, hot replacement, and building.

### Project Structure

```text
crates/
  tree-sitter-wasm-loader/   Runtime crate: GrammarRegistry, ParserPool, SpawnBlocking
  ts-wasm-build/             Build tool crate: clang invocation, WASI SDK discovery, CLI, validation
fixtures/
  grammars/json|toml/        Grammar C sources (with upstream commit provenance and LICENSE)
  wasm/                      Prebuilt fixtures used directly by offline tests
  queries/json/              Sample highlights.scm
scripts/
  bootstrap-tools.sh         Install project-local cmake (if missing) and WASI SDK
  bootstrap-wasi-sdk.sh
  bootstrap-cmake.sh
  build-fixtures.sh          Rebuild fixtures/wasm/*.wasm
  test.sh                    Format check + clippy + cargo test
docs/
  DESIGN.md                  Architecture, concurrency model, and design decisions
  EDITOR_INTEGRATION.md      Editor integration guide, async adapters, hot reload, build pipeline
  BENCHMARK.md               Native vs WASM benchmark environment, method, and results
examples/                    Minimal editor example and Native/WASM benchmark (under the runtime crate's examples/)
```

### Requirements

- Rust 1.90+ (tested on macOS arm64 with Rust 1.98.1)
- `cmake`: required when building `tree-sitter`'s `wasm` feature through `wasmtime-c-api-impl`; the repository scripts can install it under `.tools/`.
- WASI SDK: required to compile `.wasm` grammars; `scripts/bootstrap-wasi-sdk.sh` installs WASI SDK 34 under `.tools/wasi-sdk`.
- Prebuilt fixtures are committed, so runtime tests can run without WASI SDK; `scripts/test.sh` and `REQUIRE_WASI_SDK=1` enforce the full build chain.

### Quick Start

```bash
# 1. Install build tools into project-local .tools/ (cmake + wasi-sdk 34)
./scripts/bootstrap-tools.sh

# 2. Run the full check: fmt + clippy + tests
./scripts/test.sh

# Or use cargo directly (ensure cmake is on PATH first)
cargo test --workspace --all-targets

# 3. Run the minimal editor example: load json.wasm, parse, and run the highlights query
cargo run -p tree-sitter-wasm-loader --example minimal_editor

# 4. Compile a grammar to wasm
cargo run -p ts-wasm-build -- build \
  --name json \
  --source fixtures/grammars/json/src \
  --output fixtures/wasm/json.wasm \
  --force

# 5. Validate a wasm grammar
cargo run -p ts-wasm-build -- validate \
  --name json \
  --wasm fixtures/wasm/json.wasm

# 6. Show the resolved WASI SDK / clang version
cargo run -p ts-wasm-build -- doctor
```

Equivalent Makefile targets: `make bootstrap`, `make test`, `make check`, `make fixtures`, `make demo`, `make bench`.

### Benchmark: Native vs WASM

`crates/tree-sitter-wasm-loader/examples/tree_sitter_benchmark.rs` compares native JSON/TOML grammars with the repository's `fixtures/wasm/*.wasm` files:

```bash
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark

# Specify mode, input size, and iteration count
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- \
  --mode all --size-kib 1024 --iterations 20

# Run native / wasm modes separately to observe process RSS in isolation
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- --mode native
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- --mode wasm
```

What it measures:

- Initial loading time of WASM grammars
- Full-parse average time, best time, and throughput for JSON/TOML
- Incremental parse time after inserting a space at a fixed position
- Query execution time for the JSON `highlights.scm`
- Process RSS checkpoints (Linux reads `/proc/self/status`, other Unix systems use `ps`; prints unavailable if neither works)

Native grammars come from the `tree-sitter-json` and `tree-sitter-toml-ng` dev-dependencies; WASM uses the committed fixtures and does not require WASI SDK. Use `--release` for meaningful numbers. Results depend on the grammar, input shape, machine, and build configuration; treat them as order-of-magnitude references and do not use them as fixed CI thresholds. See [docs/BENCHMARK.md](docs/BENCHMARK.md) for the latest test date, machine environment, and full results.

### Library Usage

```rust
use tree_sitter_wasm_loader::GrammarRegistry;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("json", "/path/to/grammars/json.wasm"));

    let language = futures::executor::block_on(registry.load("json"))?;
    let tree = registry.parse(&language, r#"{"ok": true}"#, None)?;
    assert_eq!(tree.root_node().kind(), "document");
    Ok(())
}
```

Implement `SpawnBlocking` in your tokio/smol editor to connect grammar loading to the existing runtime. See [docs/EDITOR_INTEGRATION.md](docs/EDITOR_INTEGRATION.md) for details.

### Build Constraints

- Grammar names must be snake_case: `[a-z_][a-z0-9_]*`, because the WASM module entry symbol is `tree_sitter_<name>`.
- The current builder supports `parser.c` plus an optional `scanner.c`; `scanner.cc` / `scanner.cpp` return an explicit error. C++ scanner support can be added to the builder if needed.
- All `WasmStore` instances must come from the same `wasmtime::Engine`; this library owns that engine inside `GrammarRegistry` / `ParserPool`.
- The runtime crate does not include extension manifests, git downloads, HTTP, LSP, or UI logic; those belong in the host editor or a separate extension-management crate.

### References

- [Tree-sitter documentation](https://tree-sitter.github.io/tree-sitter/)
- [Tree-sitter WASM bindings and runtime implementation](https://github.com/tree-sitter/tree-sitter/tree/master/lib)
- [Wasmtime documentation](https://docs.wasmtime.dev/)

### License

This project is licensed under the [Apache License 2.0](LICENSE).

The bundled JSON and TOML grammar fixtures (`fixtures/grammars/json`, `fixtures/grammars/toml`) come from upstream tree-sitter grammars and remain under their respective MIT licenses; see `fixtures/grammars/*/README.md` for provenance and commit records.
