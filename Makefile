# pflow-solana. `make verify` is the one command that checks everything.
.PHONY: all test generate check keys build parity mutants verify toolchain fmt clippy clean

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

## everything: tests, freshness, anchor build, parity, mutants
verify:
	./scripts/verify.sh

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
