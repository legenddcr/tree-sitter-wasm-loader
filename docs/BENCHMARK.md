# Native vs WASM Tree-sitter 基准测试记录

本文记录 `crates/tree-sitter-wasm-loader/examples/tree_sitter_benchmark.rs` 的测试环境、方法、结果和限制。测试用于展示 Native grammar 与 WASM grammar 的数量级差异，不代表所有 grammar 或编辑器的固定性能。

## 最新测试环境

- **测试日期**：2026-12-31 12:29 CST
- **机器**：MacBook Pro（Mac17,2），Apple M5，10 核（4 性能核 + 6 能效核），32 GB 内存
- **系统**：macOS 27.3.1（Build 26C91），Darwin 27.3.0，arm64
- **工具链**：rustc 1.98.1，cargo 1.98.1（stable-aarch64-apple-darwin）
- **构建配置**：`--release`
- **依赖版本**：
  - `tree-sitter` 0.27.3（启用 `wasm` feature）
  - `wasmtime` / `wasmtime-c-api-impl` 48.0.12
  - `tree-sitter-json` 0.24.8（Native）
  - `tree-sitter-toml-ng` 0.7.0（Native）
  - `cc` 1.16.0
- **Fixture**：
  - `fixtures/wasm/json.wasm`：JSON grammar，无 external scanner
  - `fixtures/wasm/toml.wasm`：TOML grammar，带 external scanner
  - `fixtures/queries/json/highlights.scm`：Query 测试查询

## 测试方法

运行命令：

```bash
# 分开运行 native / wasm，避免同一进程状态影响内存观测
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- \
  --mode native --size-kib 1024 --iterations 20
cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark -- \
  --mode wasm --size-kib 1024 --iterations 20
```

- 输入为程序合成的约 1 MiB JSON 和 TOML：测试运行中 JSON 为 1,048,545 字节，TOML 为 1,048,590 字节。
- 每个解析场景先执行一次不计时的预热解析，再循环 20 次，报告中位数平均值和最佳值。
- 增量解析在每个迭代中向源文本中点附近的空白处插入一个空格，同时用 `InputEdit` 更新上一棵语法树，再把旧树传给 `Parser::parse` / `GrammarRegistry::parse`。
- Query 测试只统计 `QueryCursor::matches` 的遍历耗时，不包含 `Query::new` 的编译耗时；JSON 高亮查询捕获数为 194,488。
- WASM 加载时间包含首次读取 `.wasm`、Wasmtime 编译模块，以及 JSON 首次加载时创建 `WasmStore` 的开销。
- RSS 由基准程序通过 `ps` 读取（macOS），并使用 `/usr/bin/time -l` 记录最大常驻内存。

## 2026-12-31 Release 测试结果

### 解析性能

| 场景 | Native 平均 | Native 最佳 | WASM 平均 | WASM 最佳 | WASM / Native |
|---|---:|---:|---:|---:|---:|
| JSON 全量解析 1 MiB | 48.82 ms（20.5 MiB/s） | 48.14 ms | 68.70 ms（14.6 MiB/s） | 67.77 ms | **约 1.41x** |
| TOML 全量解析 1 MiB | 49.86 ms（20.1 MiB/s） | 49.33 ms | 70.78 ms（14.1 MiB/s） | 70.11 ms | **约 1.42x** |
| JSON 小编辑增量解析 | 1.34 ms | 1.27 ms | 1.33 ms | 1.26 ms | 基本持平 |
| TOML 小编辑增量解析 | 8.81 ms | 4.28 ms | 8.87 ms | 4.30 ms | 基本持平 |
| JSON highlights Query | 37.55 ms | 37.31 ms | 37.08 ms | 36.88 ms | 基本持平 |

### WASM 首次加载

| Grammar | 首次加载耗时 |
|---|---:|
| JSON | 5.67 ms |
| TOML | 6.06 ms |

首次加载仅在 grammar 第一次被加载时发生，加载完成后 `Language` 会缓存在 `GrammarRegistry` 中。

### 内存

| 模式 | 启动 RSS | WASM 加载后 RSS | 基准结束 RSS | `/usr/bin/time -l` 最大 RSS |
|---|---:|---:|---:|---:|
| Native | 4,416 KiB | — | 115,856 KiB（约 113.14 MiB） | 118,669,312 B（约 113.17 MiB） |
| WASM | 5,088 KiB | 17,200 KiB（约 16.80 MiB） | 127,744 KiB（约 124.75 MiB） | 130,809,856 B（约 124.75 MiB） |

- 加载 2 个 WASM grammar 后，相比启动基线增加约 12,112 KiB（约 11.83 MiB），包含 Wasmtime engine/store 初始化和两个 grammar 的模块/实例数据。
- 解析 1 MiB 文件后的高 RSS 主要来自语法树和内存分配器保留的高水位；Native 与 WASM 的语法树部分基本一致。
- 单独运行 `--mode wasm` 是为了避免 Native 阶段的分配器高水位影响 WASM 的加载内存观测。

## 结论

1. Release 构建下，WASM grammar 的全量解析比原生慢约 1.4x；差距来自逐 token 跨 host/WASM 边界以及 WASM 内 `advance` 回调。
2. 小编辑增量解析和 Tree-sitter Query 基本持平，因为语法树复用、Query 编译/执行都在宿主原生层。
3. WASM 的主要额外成本是首次加载编译（本机约 6 ms）和常驻内存（本机约 12 MiB / 2 个 grammar，含 Wasmtime 运行时基线）。
4. 这些数据仅用于量级参考：实际耗时和内存会受 grammar、external scanner、输入文件形态、编译配置和机器环境影响，不应写成 CI 固定阈值。
