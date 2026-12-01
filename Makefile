# pflow-solana. `make verify` is the one command that checks everything.
.PHONY: all test generate check keys build parity mutants verify verify-bazel bazel-test toolchain fmt clippy clean

all: test check

## the generator's unit tests (no Solana toolchain needed)
test:
	cargo test

## regenerate anchor/ from the nets
generate:
	cargo run --quiet -- generate --out anchor

## fail if anchor/ is not exactly what the nets generate
check:
	cargo run --quiet -- check --out anchor

## write the derived program keypairs to anchor/target/deploy
keys:
	cargo run --quiet -- keys --out anchor

## anchor build: compile every generated program
build: keys
	. ./toolchain.env && cd anchor && anchor build --tools-version $$PLATFORM_TOOLS_VERSION \
	  && cargo build-sbf --manifest-path receiver/Cargo.toml --tools-version $$PLATFORM_TOOLS_VERSION --sbf-out-dir target/deploy

## replay each net's trace against its compiled program (LiteSVM)
parity: build
	cd anchor && cargo test -- --nocapture

## break each program on purpose; its parity test must fail
mutants: build
	./scripts/mutants.sh

## everything: tests, freshness, anchor build, parity, mutants (cargo), then
## the Bazel graph (docs/bazel.md) when bazelisk or bazel is on PATH
verify:
	./scripts/verify.sh
	$(MAKE) verify-bazel

BAZEL ?= $(shell command -v bazelisk 2>/dev/null || command -v bazel 2>/dev/null || echo none)
BAZEL_TARGETS = $(if $(BACKEND),//backends/$(BACKEND)/...,//...) $(if $(STD),--test_tag_filters=std:$(STD))

## bazel test //...: one row per standard (codegen, cargo-build-sbf, LiteSVM
## trace, its conformance slice). STD=ERC20 is one row; BAZEL=none skips it.
verify-bazel:
	@if [ "$(BAZEL)" = none ]; then \
		echo "no bazelisk/bazel on PATH: skipped bazel test //... (the cargo run above covered the same programs)"; \
	else \
		echo "$(BAZEL) test $(BAZEL_TARGETS)"; \
		"$(BAZEL)" test $(BAZEL_TARGETS); \
	fi

## CI's bazel job: every target, failing if MODULE.bazel.lock (crate_universe's
## resolution of the two Cargo.locks) is stale. Any local bazel run refreshes it.
bazel-test:
	@if [ "$(BAZEL)" = none ]; then echo "bazel-test needs bazelisk or bazel on PATH" >&2; exit 1; fi
	"$(BAZEL)" test --lockfile_mode=error //...

## install the pinned Solana + Anchor toolchains into $$HOME
toolchain:
	./scripts/install-toolchain.sh

fmt:
	cargo fmt

clippy:
	cargo clippy --all-targets -- -D warnings

clean:
	cargo clean
	rm -rf anchor/target
