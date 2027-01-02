# 外部编辑器集成方案

本文档说明如何把 `tree-sitter-wasm-loader` 接入你自己的编辑器。目标是一个最小但完整的落地路径：语言配置 → 按需加载 grammar → 后台解析 → 查询高亮 → 扩展热重载。

## 1. 依赖方式

在自己的 workspace 中通过 path 或 git 依赖运行时 crate：

```toml
# 你的编辑器 workspace Cargo.toml
[dependencies]
tree-sitter-wasm-loader = { path = "../tree-sitter-wasm-loader/crates/tree-sitter-wasm-loader" }
```

如果还需要在自己的构建流水线里编译 grammar：

```toml
[build-dependencies] # 或者放在单独的 build/CLI crate 中
ts-wasm-build = { path = "../tree-sitter-wasm-loader/crates/ts-wasm-build" }
```

运行时 crate 重新导出了 `Language`、`Parser`、`Tree`、`Query`、`QueryCursor`、`StreamingIterator` 和 `wasmtime`，因此编辑器通常不需要再单独依赖同版本的 `tree-sitter`，避免类型版本不一致。

## 2. 宿主需要负责的部分

`tree-sitter-wasm-loader` 只负责 **grammar 的加载、缓存、解析器池**。以下属于宿主编辑器：

1. 文件扩展名/首行语言检测；
2. 语言配置（语言名、grammar 名、queries 目录、matcher）；
3. `.scm` 查询文件读取、`Query::new` 编译、主题/highlight map；
4. Buffer 状态、增量解析、Tree 生命周期；
5. 扩展/插件的安装、manifest、权限、卸载；
6. UI 错误展示和重试入口。

推荐把语言配置和 grammar 注册解耦：

```toml
# languages/rust.toml 示例
name = "Rust"
grammar = "rust"
path_suffixes = ["rs"]

[queries]
highlights = "queries/rust/highlights.scm"
outline = "queries/rust/outline.scm"
```

```toml
# grammars 目录布局示例
# <install_root>/grammars/rust.wasm
```

宿主启动时扫描已安装的 grammar，把它注册进 registry：

```rust
use std::path::PathBuf;
use tree_sitter_wasm_loader::GrammarRegistry;

fn register_installed_grammars(
    registry: &GrammarRegistry,
    install_root: &std::path::Path,
) {
    for grammar in ["json", "rust", "toml"] {
        let wasm_path = install_root.join("grammars").join(format!("{grammar}.wasm"));
        if !registry.register_wasm_path(grammar, wasm_path) {
            // 返回 false 表示同名 native grammar 已存在，扩展不应覆盖它
            log::warn!("skipping wasm grammar `{grammar}`: a native grammar is registered");
        }
    }
}
```

只有当某个文件真的被打开、需要对应的语言时，才调用 `registry.load(grammar_name)`。不要启动时把所有 grammar 全部加载，否则失去懒加载意义，也会增加启动时间和内存。

## 3. 运行时适配：接入 tokio / smol / 线程池

`GrammarRegistry` 默认使用 `ThreadSpawner`：每次加载 grammar 开一个操作系统线程，加载完线程退出。对于低频的 grammar 加载这已经足够，而且不引入 async runtime 依赖。

如果你的编辑器已经有 tokio，建议实现 `SpawnBlocking`，把加载放到 tokio 的 blocking pool：

```rust
use std::io;
use std::sync::Arc;
use tree_sitter_wasm_loader::{GrammarRegistry, SpawnBlocking};

struct TokioSpawner;

impl SpawnBlocking for TokioSpawner {
    fn spawn_blocking(
        &self,
        task: Box<dyn FnOnce() + Send + 'static>,
    ) -> io::Result<()> {
        tokio::task::spawn_blocking(move || task());
        Ok(())
    }
}

fn create_registry() -> Result<GrammarRegistry, Box<dyn std::error::Error>> {
    // 也可以注入 Wasmtime Engine：
    // GrammarRegistry::with_engine(engine, Arc::new(TokioSpawner))
    Ok(GrammarRegistry::with_spawner(Arc::new(TokioSpawner))?)
}
```

smol 用户可以使用 `smol::unblock` / 自己的后台线程池；关键是让 `spawn_blocking` 不要在 UI/主线程同步执行 `task()`。如果自定义 `SpawnBlocking` 把任务内联执行，会阻塞调用 `load()` 的线程，并可能在 registry 状态锁上产生不必要的等待。

**实现契约**：`spawn_blocking` 返回 `Ok(())` 就意味着任务最终会被执行一次。registry 没有超时机制，如果任务被接收后又被丢弃（例如 runtime 正在关闭、队列被清空），所有 `load()` 的调用方会永久等待。需要「可能不执行」的语义时，请返回 `Err`，让等待者立即拿到 `GrammarError::Spawn`。如果担心加载卡死，可以在自己的 future 外面包一层 runtime 提供的 timeout。

> 注意：`load()` 在调用时就会触发加载（eager start），返回的 future 只负责等待结果。因此请在打开文件/需要语言时调用，不要无意义地在 UI 线程提前调用大量 `load()`。

### 3.1 引擎配置与资源限制

`GrammarRegistry::new()` 使用 `wasmtime::Config::new()` 的默认配置。如果你需要为不可信 grammar 收紧限制（epoch interruption、内存上限等），用 `GrammarRegistry::with_engine(engine, spawner)` 传入自己配置的 `tree_sitter_wasm_loader::wasmtime::Engine`。所有 store 必须来自同一个 engine，且 wasmtime 版本要和本 crate 链接的一致，因此不要从别处另建 engine。

grammar 名必须与模块导出的 `tree_sitter_<name>` 一致，且不能包含 NUL；注册时不校验，第一次 `load()` 时才会暴露为 `GrammarError::WasmLoad` 或 `GrammarError::InvalidName`。

## 4. 最小接入流程（伪代码）

```rust
use std::sync::Arc;

use tree_sitter_wasm_loader::{
    GrammarError, GrammarRegistry, Language, Query,
};

struct Editor {
    registry: GrammarRegistry,
    // language_id -> Arc<LoadedLanguage>
    loaded_languages: HashMap<String, Arc<LoadedLanguage>>,
}

struct LoadedLanguage {
    language: Language,
    queries: CompiledQueries,
}

struct CompiledQueries {
    highlights: Option<Query>,
    outline: Option<Query>,
}

impl Editor {
    async fn language_for_file(
        &mut self,
        path: &std::path::Path,
        content: &str,
    ) -> Result<Arc<LoadedLanguage>, GrammarError> {
        let language_config = self.detect_language(path, content); // 宿主自己的语言检测
        let grammar_name = language_config.grammar; // 例如 "json"

        if let Some(loaded) = self.loaded_languages.get(&language_config.name) {
            return Ok(Arc::clone(loaded));
        }

        // 1. 按需加载 WASM grammar（并发调用自动去重）
        let language = self.registry.load(grammar_name).await?;

        // 2. 编译宿主侧 .scm 查询（CPU 工作，最好放在后台任务里）
        let queries = compile_queries(&language, &language_config.queries)?;

        let loaded = Arc::new(LoadedLanguage { language, queries });
        self.loaded_languages
            .insert(language_config.name, Arc::clone(&loaded));
        Ok(loaded)
    }

    async fn reparse_buffer(&self, buffer: &mut Buffer) -> Result<(), GrammarError> {
        let loaded = Arc::clone(&buffer.language);
        let source = buffer.text().to_string();
        let old_tree = buffer.tree.take();

        // parse 是同步 CPU 工作；编辑器里用 spawn_blocking/后台线程调用
        let tree = self
            .registry
            .parser_pool()
            .parse(&loaded.language, source.as_bytes(), old_tree.as_ref())?;
        buffer.tree = Some(tree);
        Ok(())
    }
}
```

### 4.1 解析与增量解析

- `GrammarRegistry::parse(&language, text, old_tree)` 返回 `Result<Tree, GrammarError>`。
- 需要增量解析时，将上一次的 `Tree` 以 `Some(&old_tree)` 传入；如果 Buffer 发生编辑，请先用 `Tree::edit` 更新旧树再重新解析。
- 解析在 parser 池中借出的 parser 上执行，锁只在借/还时持有；多个文件可以并行解析。
- `Tree`、`Language` 都是 `Send + Sync`，但仍建议大文件解析放到后台线程，解析完成后把结果发回 UI 层更新高亮/outline。
- 如果你需要自定义 `ParseOptions`（进度回调、取消解析等），使用 `registry.with_parser(|parser| { ... })` 或 `registry.parser_pool().with_parser(...)`。每次借出的 parser 都会先 `reset()` 并清空 `included_ranges`，避免上一次取消的解析残留状态。

### 4.2 查询编译与高亮

`tree-sitter-wasm-loader` 不替你管 `.scm`；加载到 `Language` 后：

```rust
use tree_sitter_wasm_loader::{Language, Query, QueryError};

fn compile_highlight_query(
    language: &Language,
    source: &str,
) -> Result<Query, QueryError> {
    Query::new(language, source)
}
```

- 查询编译只需要 `Language`，不需要 `WasmStore`，可以在后台线程做。
- Query 和 Language 生命周期绑定：把编译好的 `Query` 与 `Language` 一起放进 `LoadedLanguage`，不要在查询仍在使用时丢弃语言对象。
- 如果支持主题切换/多主题，保留 capture 名到颜色的映射层即可，不需要重新加载 grammar。

## 5. 扩展热重载与卸载

宿主扩展管理器负责调用 registry 的生命周期 API：

```rust
// 安装或升级扩展后：替换同名 grammar（返回 false 表示被同名 native grammar 挡住）
let registered = registry.register_wasm_path("rust", new_wasm_path);

// 卸载扩展时：只移除 WASM grammar，不删除内置 native grammar
let removed = registry.remove_wasm("rust");

// 某个 grammar 加载失败（比如文件损坏）后用户重试
let invalidated = registry.invalidate("rust");
```

语义与推荐处理：

| 场景 | 行为 |
|---|---|
| 扩展安装/升级，重新 `register_wasm_path` | 新注册获得新 generation；若旧 grammar 正在加载，旧 waiters 收到 `GrammarError::Superseded`，旧加载任务完成后结果被丢弃，不会覆盖新路径。 |
| 扩展卸载，`remove_wasm` | 移除 WASM slot；加载中的 waiters 收到 `GrammarError::Removed`。已打开 buffer 如果仍持有 `Language` / `Tree` / `Query`，它们不会立即失效；建议等对应 buffer 关闭后再释放这些引用。 |
| 内置语言与扩展同名 | `register_wasm_*` 返回 `false`，并保留 native grammar。扩展卸载调用 `remove_wasm` 也不会动 native grammar。 |
| 用户重试失败 grammar | 调用 `invalidate(name)` 把 `Failed` 重置为 `Unloaded`，或者直接重新 `register_wasm_path`。 |
| 需要诊断/刷新 UI | 使用 `state(name)`、`grammar_names()`、`loaded_language(name)`、`revision()`。 |

注意：如果旧 grammar 正在被正在编辑的 buffer 使用，热替换后建议对新解析使用新 `Language`，旧 buffer 在下次重新解析/关闭前继续使用旧 `Language` 引用，而不是强行销毁正在被查询/语法树引用的对象。

可以给宿主加一个薄薄的扩展管理事件层（例如基于自己的 `EventEmitter` / channel），在 register/remove 后刷新语言选择器和状态面板；registry 本身不依赖这些 UI 机制。

## 6. 构建与打包 grammar

### 6.1 单个 grammar 编译

```bash
cargo run -p ts-wasm-build -- build \
  --name rust \
  --source /path/to/tree-sitter-rust/src \
  --output /path/to/install/grammars/rust.wasm
```

- `--source` 指向包含 `parser.c`（和可选 `scanner.c`）的目录，通常是 grammar 仓库的 `src/`。
- grammar 名必须与导出符号一致：`tree_sitter_<name>`；builder 会校验 `[a-z_][a-z0-9_]*`。
- 默认会在写盘前用运行时校验模块；如果只需要编译可以传 `--no-validate`，但正式发布产物建议始终校验。
- 重复构建且源文件没变时返回 `UpToDate`；`--force` 强制重编。

### 6.2 在编辑器/扩展 CI 中集成

```rust
use ts_wasm_build::{BuildRequest, build_grammar, resolve_toolchain, validate_wasm_file};

fn build_extension_grammar(
    grammar_name: &str,
    source_dir: &std::path::Path,
    output_path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let toolchain = resolve_toolchain(None, None)?; // 或显式传入 --wasi-sdk
    let request = BuildRequest::new(
        grammar_name,
        source_dir,
        output_path,
        &toolchain.clang_path,
    );
    build_grammar(&request)?;
    let info = validate_wasm_file(grammar_name, output_path)?;
    assert!(info.is_wasm);
    Ok(())
}
```

打包建议：

- 目录采用 `<grammar_name>.wasm`，manifest 里显式记录语言名和 grammar 名字的映射，不要把展示名直接当文件名；
- 安装时先写临时目录，校验通过后再原子替换目标目录；
- 在 manifest 中记录 grammar ABI/来源 commit/校验和，方便升级 `tree-sitter` 后排查不兼容；
- 不要把第三方 `.wasm` 直接放到受信任目录后绕过校验；至少做一次 `validate_wasm_file`，并考虑签名/白名单。

### 6.3 WASI SDK 与 cmake

- 构建 `.wasm`: 需要 WASI SDK 的 `clang`（不要用系统 clang，除非它确实配置了 wasm/wasi target）。项目提供 `scripts/bootstrap-wasi-sdk.sh`。
- 编译 `tree-sitter` 的 `wasm` feature: `wasmtime-c-api-impl` 的 build script 要求 `cmake` 在 PATH 中；`scripts/bootstrap-cmake.sh` 在系统没有 cmake 时安装项目本地版本（`.tools/cmake`）。
- 在 CI 中可以先运行 `./scripts/bootstrap-tools.sh` 或在 Ubuntu runner 上安装 `cmake` + 下载 WASI SDK。

## 7. 错误处理与 UI 反馈

把 `GrammarError` 映射为可读错误，并保留 grammar 名和路径：

```rust
fn user_message(error: &tree_sitter_wasm_loader::GrammarError) -> String {
    match error {
        tree_sitter_wasm_loader::GrammarError::Read { name, path, .. } => {
            format!("无法读取语言 {name} 的语法文件: {}", path.display())
        }
        tree_sitter_wasm_loader::GrammarError::WasmLoad { name, source } => {
            format!("语言 {name} 的 wasm 语法无效: {source}")
        }
        tree_sitter_wasm_loader::GrammarError::Superseded { name } => {
            format!("语言 {name} 的语法已被新版本替换，请重试")
        }
        tree_sitter_wasm_loader::GrammarError::NotRegistered { name } => {
            format!("未安装语言 {name} 的语法")
        }
        other => format!("加载语法失败: {other}"),
    }
}
```

加载失败会缓存为 `Failed`，避免每次打开文件重复失败；UI 可以在错误提示里提供“重试”，调用 `invalidate(grammar_name)` 后重新 `load`。不要在 UI 线程 `unwrap()` 错误，也不要静默丢弃加载失败，否则用户只会看到“没有高亮”而不知道原因。

## 8. 接入检查清单

- [ ] 启动时注册 grammar 路径/bytes，但只在实际需要时 `load()`。
- [ ] 为编辑器 async runtime 实现 `SpawnBlocking`，不在 UI 线程执行 `load_language` / 解析。
- [ ] 每个打开的文件只保存 `Arc<LoadedLanguage>`，其中同时持有 `Language` 和编译好的 `Query`。
- [ ] 在同一 registry 内解析（复用 parser 池和 store），不要自己另外创建 `WasmStore`。
- [ ] 解析大文件放在后台，增量解析传入旧 `Tree`。
- [ ] 安装/升级/卸载扩展使用 `register_wasm_path` / `remove_wasm` / `invalidate`，处理 `Superseded` 和 `Removed` 错误。
- [ ] 构建流水线调用 `ts-wasm-build` 并在发布前验证产物。
- [ ] 为自己的语言配置写测试：正常加载/解析、缺失文件、损坏 wasm、并发加载、热替换。
- [ ] 明确第三方 grammar 的可信边界，不要加载任意来源的 wasm。

## 9. 参考实现

- `crates/tree-sitter-wasm-loader/examples/minimal_editor.rs`：最小可运行示例，演示注册、加载、解析和查询捕获。
- `crates/tree-sitter-wasm-loader/tests/loader_integration.rs`：并发去重、热替换、卸载、错误缓存、native 优先、并发解析和增量解析测试。
- `crates/ts-wasm-build/tests/build_integration.rs`：从 fixture C 源码编译 JSON/TOML grammar 并用运行时验证。
