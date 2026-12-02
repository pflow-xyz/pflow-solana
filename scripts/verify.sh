#!/usr/bin/env bash
# make verify: everything needed to trust what this repo generated.
#   1. the generator's own tests
#   2. the committed programs are exactly what the nets generate
#   3. anchor build compiles every generated program (and its IDL)
#   4. each program's parity test replays its net's trace in LiteSVM, and
#      holds the program to pflow-cel's conformance vectors for its net and
#      to conformance v6's traces and invariants (pflow/traces.json)
#   5. mutants: a deliberately broken program must fail its parity test
#      (and the table says which suite kills it: walk, cases or traces)
set -euo pipefail
cd "$(dirname "$0")/.."
. ./toolchain.env
export PATH="$HOME/.local/bin:$HOME/.local/share/solana/install/active_release/bin:$PATH"

step() { printf '\n==> %s\n' "$*"; }

step "toolchain"
have_anchor="$(anchor --version 2>/dev/null || true)"
have_solana="$(solana --version 2>/dev/null || true)"
case "$have_anchor" in *" ${ANCHOR_VERSION}"*) ;; *) echo "need anchor ${ANCHOR_VERSION}, have '${have_anchor}': run make toolchain" >&2; exit 1 ;; esac
case "$have_solana" in *" ${SOLANA_VERSION} "*) ;; *) echo "need solana ${SOLANA_VERSION}, have '${have_solana}': run make toolchain" >&2; exit 1 ;; esac
echo "$have_anchor; $have_solana; platform-tools ${PLATFORM_TOOLS_VERSION}"

step "generator tests"
cargo test --quiet

step "generated code matches the nets"
cargo run --quiet -- check --out anchor
cargo run --quiet -- coverage

step "anchor build (every program)"
cargo run --quiet -- keys --out anchor
# Build from the sources just checked: cargo trusts mtimes, and a file
# restored with an old one (a checkout, rsync, a mutant run) would leave a
# stale .so in target/deploy.
touch anchor/programs/*/src/*.rs
(cd anchor && anchor build --tools-version "${PLATFORM_TOOLS_VERSION}")
# The mock receiver hook is not under programs/, so anchor build skips it.
(cd anchor && cargo build-sbf --manifest-path receiver/Cargo.toml --tools-version "${PLATFORM_TOOLS_VERSION}" --sbf-out-dir target/deploy)

step "parity and conformance: each program against its net and pflow-cel's vectors, in LiteSVM"
mkdir -p target
(cd anchor && cargo test --quiet -- --nocapture 2>&1 | tee ../target/parity.log)
grep -E "steps match the net" target/parity.log
step "conformance: pflow-cel's vectors (testdata/conformance.json)"
grep -E "KNOWN DISAGREEMENT|: conformance: " target/parity.log
step "conformance v6: traces from genesis, the state carried, the net's invariants after every step"
grep -E ": traces: " target/parity.log

step "mutants: the parity tests must catch a broken program"
./scripts/mutants.sh

step "verify: ok"
