# TOML grammar fixture

- Upstream: https://github.com/tree-sitter/tree-sitter-toml
- Commit: `342d9be207c2dba869b9967124c679b5e6fd0ebe`
- Files under `src/` are copied from upstream:
  - `src/parser.c`
  - `src/scanner.c` (external scanner, exercises the builder's scanner path)
  - `src/tree_sitter/parser.h`
- License: MIT (see `LICENSE` in this directory), copyright Max Brunsfeld and contributors.

The compiled fixture `fixtures/wasm/toml.wasm` is generated with `scripts/build-fixtures.sh`
(equivalent to `ts-wasm-build build --name toml --source fixtures/grammars/toml/src ... --force`).
Do not hand-edit the generated C or compiled wasm; update the upstream commit and regenerate instead.
