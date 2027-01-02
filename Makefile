ROOT := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
export PATH := $(ROOT)/.tools/cmake/bin:$(PATH)

.PHONY: bootstrap build test fmt clippy check fixtures demo bench clean

bootstrap:
	./scripts/bootstrap-tools.sh

build: bootstrap
	cargo build --workspace --all-targets

test: bootstrap
	REQUIRE_WASI_SDK=1 cargo test --workspace --all-targets

fmt:
	cargo fmt --all

clippy: bootstrap
	cargo clippy --workspace --all-targets -- -D warnings

check: bootstrap
	./scripts/test.sh

fixtures: bootstrap
	./scripts/build-fixtures.sh

demo: bootstrap
	cargo run -p tree-sitter-wasm-loader --example minimal_editor

bench:
	cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark

clean:
	cargo clean
