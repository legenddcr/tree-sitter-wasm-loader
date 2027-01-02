# 设计文档：Tree-sitter WASM 动态语法加载器

## 1. 背景与目标

编辑器的语言支持通常包含两类能力：

1. 基于 Tree-sitter 的单文件、进程内语法分析（高亮、outline、auto-indent、bracket matching 等），由 grammar + `.scm` queries 驱动；
2. 外部 Language Server（LSP）提供的语义能力。

Tree-sitter grammar 最终是 C 代码（自动生成的 `parser.c` + 可选手写 external scanner）。如果以原生动态库分发，需要用户机器有 C 编译器，而且第三方 scanner 的 bug 可能直接崩溃编辑器。一种常见做法是把每个 grammar 编译成 WebAssembly，用 Wasmtime 加载执行，但**不是把整个 Tree-sitter 和语法树都放进 WASM**：

- Tree-sitter grammar 是表驱动的：解析阶段由静态数据驱动，lexing 阶段是可执行代码。
- 加载 `.wasm` 时，把 grammar 的静态表复制到宿主原生内存；
- 只有 lexer / external scanner 的代码在 WASM 实例中运行；
- 语法树在宿主原生内存中构建，`.scm` query 也在宿主原生命中执行。

这避免了每次按键都把巨大的语法树在 WASM 线性内存和宿主之间复制，同时保留了 WASM 的沙箱与跨平台分发能力。相关公开文档：

- [Tree-sitter](https://tree-sitter.github.io/tree-sitter/)
- Tree-sitter WASM 绑定与运行时实现：[`wasm_language.rs`](https://github.com/tree-sitter/tree-sitter/blob/master/lib/binding_rust/wasm_language.rs)、[`wasm_store.c`](https://github.com/tree-sitter/tree-sitter/blob/master/lib/src/wasm_store.c)

本项目的目标是提供一个独立的、可复用的、面向 Agent 友好的 Rust 实现，支持按语言动态加载 WASM Tree-sitter grammar 以及对应的构建链路。

### 目标

- 独立 crate，不依赖具体编辑器 UI 框架、LSP、settings 或扩展管理框架。
- 运行时按需加载 grammar，支持路径和内存 bytes 两种来源。
- 支持 native grammar 与 WASM grammar 共存，native 优先。
- 线程安全、运行时无关、错误可传播到 UI。
- 提供 grammar 构建/校验 CLI 和可离线运行的 fixture 测试。
- 明确记录设计决策和已知限制。

### 非目标

- 不实现语言检测、语言配置解析、`.scm` 查询目录管理（这些属于宿主编辑器）。
- 不实现扩展商店、manifest 下载、版本管理、HTTP 客户端或 LSP 适配器。
- 不把编辑器本身编译到 WASM（那是另一条架构路径，需要处理 WebAssembly 内部动态链接和线程实例问题）。
- 不实现 grammar 自动卸载/GC；v1 加载后在 registry 中缓存，直到显式移除。

## 2. 架构总览

```text
+------------------------------ 宿主编辑器 ------------------------------+
|                                                                        |
|  GrammarRegistry (Clone, Arc<Inner>)                                   |
|    ├─ RegistryState: RwLock<HashMap<Arc<str>, GrammarSlot>>            |
|    ├─ ParserPool: Mutex<Vec<Parser>>                                   |
|    │    └─ 每个 Parser 持有一个 WasmStore                              |
|    └─ SpawnBlocking: Arc<dyn SpawnBlocking>                            |
|                                                                        |
|  SpawnBlocking                        编辑器控制                    |
|    ├─ ThreadSpawner (默认)             ├─ 语言检测 / 语言配置          |
|    ├─ TokioSpawner (宿主适配)          ├─ .scm 查询编译与缓存          |
|    └─ 自定义线程池                     ├─ Buffer / 增量解析             |
|                                        └─ 错误提示 / 扩展热重载        |
+------------------------------------------------------------------------+
                              │
                              ▼
                 tree_sitter::WasmStore (wasmtime)
                              │
                              ▼
                  grammar.wasm (parser.c + scanner.c)
```

### 2.1 关键对象生命周期

- `wasmtime::Engine`：每个 registry 创建并持有唯一一个；所有 `WasmStore` 都由它创建。
- `WasmStore`：可变、一次只能绑定一个 `Parser`。`Parser::set_wasm_store` 移交所有权，`Parser::take_wasm_store` 取回。
- `Language`：从 `WasmStore::load_language` 返回，引用计数且 `Send + Sync`；内部保存编译后的 wasmtime module 和已复制到宿主的 grammar 静态表。它可以跨 parser/store 共享。
- `Parser`：从池中借出时带自己的 `WasmStore`；首次解析某个 WASM language 时，store 会按需实例化该 language 的 module。
- `Tree` / `Query`：在宿主原生内存上工作，不占用 `WasmStore` 的解析期状态。

因此运行时模型是：

- `Language` 共享；
- `WasmStore` 独占于某个 parser；
- 所有 store 共享同一 `Engine`，保证 `Language` 内编译好的 module 能在任一 store 中实例化。

## 3. Registry 状态机

```text
                 register_wasm
   (none) ───────────────────────► Unloaded(source, generation)
                                        │ load()
                                        ▼
                                     Loading(data, waiters)
                                    /                    \
                     success       /                      \  failure
                                  ▼                        ▼
                              Loaded(data, language)   Failed(data, error)

任何非 Native 状态 ── remove_wasm() ──► (none)

Native(language)  ── register_native() ──► 一直覆盖同名 WASM 状态
WASM 注册遇到已存在的 Native ──► 拒绝（返回 false）

Loaded / Failed ── invalidate() ──► Unloaded(source, new generation)
```

### 3.1 Slot 字段

```rust
struct SlotData {
    source: GrammarSource, // Path(PathBuf) 或 Bytes(Arc<[u8]>)
    generation: u64,
}

enum GrammarSlot {
    Native(Language),
    Unloaded(SlotData),
    Loading { data: SlotData, waiters: Vec<oneshot::Sender<Result<Language, Arc<GrammarError>>>> },
    Loaded { data: SlotData, language: Language },
    Failed { data: SlotData, error: Arc<GrammarError> },
}
```

### 3.2 并发与去重

`load(name)` 被调用时立即执行 `begin_load`（不等待 future 被 poll），因此调用 `load()` 就会启动加载。后续 `await` 只是等待结果。这样便于在编辑器打开文件时提前触发加载，即使调用方之后才 await。

- `Native` / `Loaded`：立即通过 oneshot channel 返回缓存的 `Language` clone（引用计数增加，很便宜）。
- `Failed`：立即返回缓存的 `Arc<GrammarError>`，避免对坏 grammar 反复读盘/编译。
- `Loading`：把新的 sender 加入 `waiters` 列表，等第一次加载完成时统一广播结果。
- `Unloaded`：把 slot 改成 `Loading`，通过 `SpawnBlocking::spawn_blocking` 启动一个阻塞任务；任务内读文件（如果是路径来源）并调用 `ParserPool::load_language`。

加载完成后 `finish_load` 在写锁内检查当前 slot 的 `generation`：

- 一致且仍为 `Loading`：写入 `Loaded` 或 `Failed`，然后唤醒全部 waiters；
- 不一致（加载期间被重新注册或被 native 覆盖）：丢弃旧结果，不覆盖新状态；旧的 waiters 在替换 slot 时已经收到 `Superseded`；
- slot 已被删除：丢弃结果，waiters 在删除时已经收到 `Removed`。

加载步骤（读文件 + `load_language`）包在 `catch_unwind` 里，panic 会转成 `LoadTaskFailed` 并照常走 `finish_load`。否则加载线程会在提交结果前死掉，slot 永远停在 `Loading`，waiters 永久挂起 —— 这是实测确认过的失败模式。registry 自身没有超时，因此 `SpawnBlocking` 实现必须保证「要么最终执行任务，要么返回错误」。

### 3.3 设计决策与并发保护

加载完成时会在写锁内校验 slot 的 `generation`：如果加载期间 grammar 被重新注册或被 native 覆盖，旧结果会被丢弃，不会覆盖新的状态。`remove` / 热替换也会主动清理 waiters 并发送明确错误，而不是让接收端得到模糊的 channel 关闭。

其他设计决策：

- 显式注册 grammar 名字与来源（路径或内存 bytes），不依赖文件名推导；
- 提供 `invalidate` 重试失败 grammar；
- 提供 `state()`、`loaded_language()`、`grammar_names()`、`revision()` 查询接口；
- 通过 `SpawnBlocking` 注入阻塞任务调度，不绑定具体异步运行时；
- 加载步骤有 panic 保护，grammar 名会先做 NUL 校验；
- parser 池最多缓存 16 个空闲 parser，避免并发峰值后无限占用内存。

## 4. ParserPool 与线程模型

```rust
pub struct ParserPool {
    engine: wasmtime::Engine,
    parsers: Mutex<Vec<Parser>>,
}
```

`with_parser`：

1. 从池中 pop 一个 parser；
2. 若复用已有 parser：调用 `parser.reset()` 和 `parser.set_included_ranges(&[])`。Tree-sitter 在取消解析等路径上会保留未完成状态，必须重置；
3. 在锁外执行调用方闭包；
4. 无论闭包成功或失败，都把 parser push 回池（池满则丢弃）。

`load_language`：

1. 校验 grammar 名不含 NUL（tree-sitter 绑定层用 `CString::new(name).unwrap()`，含 NUL 会 panic）；
2. 借出 parser；
3. `take_wasm_store()`；
4. `store.load_language(grammar_name, bytes)`；
5. **无条件** `set_wasm_store(store)` 把 store 还给 parser（即使加载返回错误）；
6. 归还 parser；
7. 返回 `Language` 或带 grammar 名上下文的错误。

`parse`：

1. 借出 parser；
2. `parser.set_language(language)`；
3. `parser.parse(text, old_tree)`；
4. 归还 parser。

注意：

- 解析在 `Mutex` 锁外执行，多个线程可以并发解析不同文件，每个线程借到不同的 parser/store。
- 不要把同一个 `WasmStore` 给多个 parser 使用；C 层的 `TSWasmStore` 是可变且单 parser 的。
- 不要创建第二个独立 `wasmtime::Engine` 去实例化由另一个 engine 编译的 language module。
- `ParserPool::engine()` / `GrammarRegistry::engine()` 暴露共享 engine，便于宿主检查配置或复用（需确保依赖版本一致）。

## 5. 错误模型

`GrammarError` 使用 `thiserror`，按阶段区分：

| 变体 | 含义 |
|---|---|
| `NotRegistered` | grammar 名字未注册 |
| `Superseded` | 加载完成前被重新注册/覆盖 |
| `Removed` | 加载完成前被移除 |
| `LoadCancelled` | sender 未发送结果就被丢弃（例如 registry 已释放） |
| `InvalidName` | grammar 名含 NUL，无法作为 C 字符串传给 wasm |
| `LoadTaskFailed` | 加载步骤 panic（已由 `catch_unwind` 捕获） |
| `Spawn` | 阻塞任务调度失败 |
| `Read` | 读取 `.wasm` 文件失败（带路径和 grammar 名） |
| `Engine` | wasmtime engine 创建失败 |
| `WasmStore` | `WasmStore::new` 失败 |
| `MissingWasmStore` | parser 缺少 wasm store（内部不变量错误） |
| `Language` | `Parser::set_language` / `set_wasm_store` 失败（如 ABI 不兼容、缺少 store） |
| `IncludedRanges` | parser included ranges 重置/设置失败 |
| `WasmLoad` | WASM 解析/编译/实例化/入口符号缺失（带 grammar 名） |
| `ParseReturnedNone` | tree-sitter 未返回语法树 |

错误通过 `Arc<GrammarError>` 在多个 waiters 间共享，避免重复格式化大字符串。构建工具 `BuildError` 区分非法 grammar 名、缺少 `parser.c`、不支持的 C++ scanner、WASI SDK/clang 未找到、clang 进程失败、IO 失败和校验失败。

## 6. 构建链路（ts-wasm-build）

`build_grammar` 流程：

1. 校验 grammar 名为 `[a-z_][a-z0-9_]*`；
2. 检查 `<source_dir>/parser.c`，查找可选 `scanner.c`；发现 `scanner.cc`/`scanner.cpp` 时返回 `UnsupportedScanner`；
3. 依赖文件为 `parser.c`、可选 `scanner.c`、可选 `tree_sitter/parser.h`；如果输出比所有依赖都新且 `force=false`，返回 `UpToDate`；
4. 在输出目录创建 `tempfile` 临时 `.wasm` 路径；
5. 调用 WASI SDK clang：

   ```text
   -fPIC -shared -Os
   -Wl,--export=tree_sitter_<name>
   -Wl,--max-memory=4294967296
   -o <temp>.wasm
   -I <source_dir>
   [extra_flags...]
   <source_dir>/parser.c [<source_dir>/scanner.c]
   ```

   显式 `--max-memory` 让浏览器 loader 只需要改 flags 就能共享内存，也给出明确上限；
6. 如果 `validate=true`，用 `validate_wasm_grammar` 在临时 engine/store 中加载该模块，验证 WASM 能链接 tree-sitter 运行时、导出符号 `tree_sitter_<name>` 存在，且 `Language::is_wasm()` 为真；
7. `TempPath::persist` 原子替换目标文件，避免编辑器读到半个 `.wasm`；
8. 返回 `Built { output_path, wasm_bytes }`。

WASI SDK 查找顺序：

1. `WASI_SDK_PATH` / `TREE_SITTER_WASI_SDK_PATH` 环境变量；
2. 仓库根的 `.tools/wasi-sdk`；
3. 当前目录向上查找 `.tools/wasi-sdk`；
4. `$HOME/.cache/wasi-sdk`。

`scripts/bootstrap-wasi-sdk.sh` 根据 OS/架构下载 WASI SDK 34 到 `.tools/wasi-sdk`。`scripts/bootstrap-cmake.sh` 在系统没有 `cmake` 时下载 CMake 4.1.1 到 `.tools/cmake`（这是编译 `wasmtime-c-api-impl` 的构建依赖）。

## 7. 安全与资源考虑

- 运行时 crate 设置 `unsafe_code = "forbid"`，不手写 unsafe。
- grammar 在 Wasmtime 沙箱中执行，无法直接访问宿主文件系统或调用宿主函数；但 grammar 仍可能消耗大量 CPU/内存（例如病理输入或 resource exhaustion）。
- 只应加载用户信任或经过审核的 grammar 来源；如果允许下载任意第三方 grammar，建议在编辑器层做：
  - 来源白名单/签名/哈希校验；
  - 安装前用 `validate_wasm_grammar` 或 `ts-wasm-build validate` 校验；
  - 限制 grammar 文件大小；
  - 不要把 grammar 加载到拥有额外宿主机能的同一个 wasmtime store / instance 中（本项目使用 tree-sitter 内部专用 store，不与扩展 WASM 共享实例）。
- 解析和加载都是 CPU 密集操作，应放在后台线程，避免阻塞编辑器 UI 线程。

## 8. 已知限制与后续可扩展点

- 不支持 C++ external scanner（`scanner.cc` / `scanner.cpp`）；builder 给出明确错误。需要时可使用两阶段编译（C parser + C++ scanner 目标文件再链接），但需要额外测试覆盖。
- 未实现 grammar 的心跳/自动卸载和 LRU；长期运行的编辑器如果频繁切换大量 grammar，可按引用计数或最近使用时间在宿主层调用 `remove`。
- 未提供 registry 事件广播（`revision()` 可供轮询/诊断）；宿主可在自己的扩展管理器中触发刷新或基于 `revision` 实现通知。
- 生成的 `Language` 的 ABI 版本由 tree-sitter 运行时兼容范围决定；升级 `tree-sitter` 依赖后需要用 `validate` 重新验证所有已打包 grammar。
- 如果宿主程序本身也要编译到 `wasm32`，需要不同的单线程/每线程 language 解析策略，不在本项目范围。
- Query 编译与缓存不在本 crate 内；`Tree`、`Language`、`Query` 都是宿主可直接使用的 tree-sitter 类型。

## 9. 模块职责

| 能力 | 本项目对应 |
|---|---|
| 全局 wasmtime engine | `ParserPool::engine` / `GrammarRegistry::with_engine` |
| Parser 池与重置 | `ParserPool` / `with_parser` |
| Grammar 懒加载状态机 | `registry.rs` `GrammarSlot` / `load` / `finish_load` |
| Native grammar 优先 | `register_native` / `register_wasm` |
| 卸载/重载 | `remove_wasm` / `remove` / `invalidate` |
| WASM grammar 编译 | `ts-wasm-build` `build_grammar` / `clang_args` |
| WASM 校验 | `validate_wasm_grammar` / `ts-wasm-build validate` |
