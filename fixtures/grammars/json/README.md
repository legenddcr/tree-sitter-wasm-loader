# JSON grammar fixture

- Upstream: https://github.com/tree-sitter/tree-sitter-json
- Commit: `254c42a6476413b776221e03982ac8ae159eeb72`
- Files under `src/` are copied from upstream:
  - `src/parser.c`
  - `src/tree_sitter/parser.h`
- License: MIT (see `LICENSE` in this directory), copyright Max Brunsfeld and contributors.

The compiled fixture `fixtures/wasm/json.wasm` is generated with `scripts/build-fixtures.sh`
(equivalent to `ts-wasm-build build --name json --source fixtures/grammars/json/src ... --force`).
Do not hand-edit the generated C or compiled wasm; update the upstream commit and regenerate instead.
