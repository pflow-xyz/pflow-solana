# Bazel in pflow-solana

The Anchor (Solana) row of the standard x backend matrix. The design is in
go-pflow's `docs/bazel.md`, part 2 is in pflow-rs's `docs/bazel.md`, and the
CosmWasm row is in pflow-cosmwasm's. Cargo stays primary. These are the
source of truth: Cargo.toml, Cargo.lock and rust-toolchain.toml for the
generator, and anchor/Cargo.toml and anchor/Cargo.lock for the generated
Anchor workspace. `make verify` still runs every cargo check first,
unchanged (`scripts/verify.sh`: tests, freshness, `anchor build`, parity,
mutants). Bazel adds per-target builds and tests, one row per canonical
standard. A change to one standard, its program or its vectors then
re-verifies only that row.

## Setup

- `MODULE.bazel`: rules_rust 0.75.0, Rust 1.99.1 (rust-toolchain.toml) and
  Bazel 7.6.1 (`.bazelversion`), the same lines as pflow-rs and
  pflow-cosmwasm so actions share remote-cache keys. The Anchor workspace pins
  Rust 1.89.0 (LiteSVM's floor). The harness builds with 1.99.1 here.
- **pflow-rs comes in twice, at one rev (0c80157).**
  - Its crates are a crate_universe git dependency: Cargo.lock's git source
    at the rev Cargo.toml pins. So Bazel builds exactly the pflow-tokenmodel
    and pflow-contract-manifest that cargo does.
  - Its Bazel module is a `bazel_dep(name = "pflow_rs")` + `git_override`
    at the same commit. It supplies `@pflow_rs//standards:standards.bzl`
    (`STANDARDS`, `LEGACY_NETS`, `standard_id`, `net_slug`, `std_tags`),
    which `bazel/programs.bzl` re-exports. It also supplies pflow-cel's
    `testdata/conformance.json` at that rev.
  - `//:pins_test` fails unless Cargo.toml's rev, Cargo.lock's source and
    the `git_override` commit are one rev, and unless
    `bazel/pflow_rs_version.env` is the module's version.
  - `//:vectors_upstream_test` (a `diff_test`) fails unless the vendored
    `testdata/conformance.json` is that file byte for byte. This replaces a
    `cmp ../pflow-rs/...` that ran only when a sibling checkout existed. The
    copy stays, because `cargo test` must work without Bazel.
- **pflow-rs's Rust targets build here.** Since ed15370 (pflow-rs#31),
  pflow-rs ships crate_universe's `cargo-bazel-lock.json` and names its hub
  `pflow_rs_crates`. So this repo's crate extension needs no isolation and
  no `--experimental_isolated_extension_usages`; pflow-cosmwasm needed both
  at the earlier pin.
- **The vectors are still cut here.** `//backends/anchor:split` cuts the
  vendored file with the generator's own `pflow_solana::conformance::slice`.
  That is the same function that computes the sha256 each program's
  `pflow/conformance.json` records, so the two cannot disagree. The output
  is pflow-rs's slice format byte for byte, but the slices are not taken
  from `@pflow_rs//backends/cel:split`. With the diff test above, the bytes
  are the same either way, and building pflow-rs's splitter would add a
  pflow-cel compile for nothing.
- Two crate_universe hubs. `@crates` is the generator, from the root
  Cargo.lock. `@anchor_crates` is the harness, from anchor/Cargo.lock:
  LiteSVM 0.15 and the Solana client crates.
- Crate annotations:
  - pflow-solidity `include_str!`s pflow-cel's vectors by a path outside its
    crate. `bazel/patches/pflow-solidity-vectors.patch` reads that path from
    the environment, as in pflow-cosmwasm.
  - The pflow-rs crates get `bazel/pflow_rs_version.env`. Without it their
    `CARGO_PKG_VERSION` would be 0.0.0.
  - LiteSVM's precompiles (solana-secp256r1-program) link OpenSSL through
    openssl-sys's `vendored` feature. rules_rust compiles openssl-src in one
    sandbox and runs openssl-sys's build script in another, so openssl-src's
    `env!("CARGO_MANIFEST_DIR")` points at nothing by then. The fix:
    `bazel/patches/openssl-src-source-dir.patch` reads the source tree's
    path from `PFLOW_OPENSSL_CONFIGURE`, and the openssl-sys annotation hands
    the tree in as build-script data. OpenSSL 3.6.3 then builds from its
    `.crate` (about 3.5 minutes once; cached after that).
- `.bazelrc` follows pflow-rs's: Bzlmod only, a per-repo disk cache,
  `--config=remote` (read-only unless a CI push), and `--config=gir`. That
  config is the resource cap for the shared laptop: 4 jobs, 30% of RAM, half
  the cores. Turn it on in a gitignored `user.bazelrc`:

      startup --host_jvm_args=-Xmx2g
      build --config=gir

## Targets

- `//:pflow_solana` (the generator library) and `//:pflow-solana` (its CLI).
- `//:unit_test` and `//:generator_test` (`tests/generator.rs`, which holds
  the committed manifest and README table to the generator).
- `//:pins_test` and `//:version_test`.
- `//:pflow_harness`: anchor/harness/src/lib.rs, built by rules_rust.
- `//backends/anchor:harness`: the one binary every row's tests run.

anchor/ holds no BUILD files, because the generator writes it whole and
`pflow-solana check` diffs it. The root package exports its files.

Per standard (`//backends/anchor`, `anchor.bzl`; every target is tagged
`std:<Name>` and `backend:anchor`):

| Label | What |
|---|---|
| `:<Name>_codegen` | the generator's program for it (`pflow-solana generate --only pflow/<Name>`): `gen/programs/<crate>/{Cargo.toml, src/lib.rs, src/rt.rs, pflow/spec.json, pflow/trace.json, pflow/conformance.json, pflow/traces.json}` |
| `:<Name>_codegen_test` | those files are the committed `anchor/programs/<crate>/` (`make check`, for one standard) |
| `:<Name>_build` | `deploy/<crate>.so`: cargo-build-sbf on the codegen's crate in anchor/'s workspace and lock (**not hermetic**, below) |
| `:<Name>_test` | the LiteSVM parity trace: the net's reference trace, step by step, against the `.so` (`pflow_harness::trace`) |
| `:<Name>_conformance` | its slice of the conformance vectors against the `.so`, each as the generator predicted (`pflow_harness::conformance`). It first checks that the program's `pflow/conformance.json` names that slice's sha256 and has one case per firing in it |
| `:<Name>_traces` | conformance v6: its slice's traces from genesis against the `.so`, the state carried from step to step, each of the net's invariants summed from the program's accounts after every step (`pflow_harness::traces`). It first checks that the program's `pflow/traces.json` names exactly that slice's sha256 and holds one trace per trace of the slice |
| `:<Name>_verify` | `_codegen_test`, `_test`, `_conformance` and `_traces` |

Two more targets serve every row. `:receiver_build` builds the mock receiver
hook (anchor/receiver), whose `.so` every test loads. `:split` cuts
testdata/conformance.json into `vectors/<name>.json`, one slice per net.

`<crate>` is `pflow_solana::plan::crate_name`: `pflow_erc20`,
`pflow_access_control_enumerable`, `pflow_zkpoll`.

### Drift checks

- **At load time**, `check_programs()` (bazel/programs.bzl, called from the
  root package) fails every build in two cases:
  - pflow-rs's `STANDARDS` (through their crate names) plus
    `LOCAL_PROGRAMS` differ from the directories under `anchor/programs/`;
  - a standard's directory lacks a file the generator writes.

  So a standard added in pflow-rs cannot go unbuilt here.
- **At build time**, `:split` fails unless the vectors' nets are exactly
  `STANDARDS` + `LEGACY_NETS` at the pinned rev.

The 8 local nets' programs (the go-pflow and bitwrap ERC examples,
coffeeshop, Gate) are not rows of the matrix. Each still gets two targets,
from its committed `anchor/programs/<program>/`, tagged `local` and
`backend:anchor`:

- `<program>_build`: its `.so`;
- `<program>_test`: its trace, its vectors and (Gate) its conformance v6 traces in LiteSVM
  (`pflow_harness::run`, as cargo's harness test runs it).

`bazel/programs.bzl`'s `LOCAL_PROGRAMS` lists them, and `LOCAL_WITHOUT_VECTORS`
lists coffeeshop, whose net has no vectors. The load-time check holds both
lists to the directories.

### What keeps the rows independent

- **The generator names slices, not the file.** A program's
  `pflow/conformance.json` records `slices_sha256` (net -> sha256 of that
  net's slice) where it used to record the whole vectors file's
  `vectors_sha256`. That one generator change (`conformance::slice`) is what
  lets an edit to one standard's vectors change one program's file. The
  whole-file pin stays where it belongs: `conformance::VECTORS_SHA256` and
  testdata/conformance-skips.json.
- **The generator runs once per standard.** It `include_str!`s the whole
  vectors file, so a vector edit re-runs all 14 `_codegen` actions. Only the
  edited standard's outputs change, though, so only its row re-runs below
  them.
- **The harness is one binary.** `:harness` is run with per-row data and
  environment (`bazel/run_with_env.sh`), and carries no data of its own.
- **Each `.so` builds from its own crate's files.** The workspace is
  anchor/Cargo.toml with its members cut to that program, plus
  anchor/Cargo.lock.
- **The template changed in two ways.** The harness template exposes
  `trace` and `conformance` separately (`run` still calls both, so cargo's
  `anchor/harness/tests/programs.rs` is unchanged). It also reads
  `PFLOW_ANCHOR_DIR` and `PFLOW_DEPLOY_DIR` when they are set; otherwise its
  paths are the workspace's.

### Measured

This was measured on gir with a warm cache and `--config=gir`, on
conformance v5 with the local rows in place, before `//:vectors_upstream_test`
existed. I renamed one pflow/ERC20 firing in testdata/conformance.json
(`ERC20/grantRole/tampered-output`) and moved the two whole-file pins
(`VECTORS_SHA256` and conformance-skips.json), as a real vector update would.
I then ran `make generate`, which changed only
`anchor/programs/pflow_erc20/pflow/conformance.json` and
`manifests/anchor.json`. Then:

    bazel test //...
    Executed 3 out of 54 tests: 54 tests pass.
      //backends/anchor:ERC20_conformance, //backends/anchor:ERC20_codegen_test,
      //:generator_test

Over the 42 matrix tests alone it is 2 of 42 (the same edit on v4 gave
3 of 46 over `//...`).

- `//:generator_test` re-runs because it holds the whole committed manifest
  to the generator, so it is meant to see every edit.
- Every `_codegen` action re-ran, since the generator relinks, but only
  ERC20's outputs changed.
- No cargo-build-sbf action re-ran, because no program's source changed.
- Today the same hand edit also re-runs `//:vectors_upstream_test`, which
  fails until pflow-rs has the edit: the vendored copy must be the pinned
  rev's.

A cold `bazel test //...` on gir took 3m43s once the harness and its
OpenSSL were built. All the programs build through one shared cargo target
directory.

## Hermetic or not

- **Hermetic:**
  - the Rust toolchain and every crate (both Cargo.locks; sha256s from them);
  - the generator and its codegen;
  - the harness and its OpenSSL, built from openssl-src's `.crate`. The
    `cc`, `perl` and `make` it runs are the host's.
- **Not hermetic:** `<Name>_build` and `:receiver_build`
  (`bazel/build_sbf.sh`). The go-pflow design planned platform-tools,
  Agave and the Anchor CLI as sha-pinned `http_archive`s and vendored
  crates built `--offline`. That is not done. Instead:
  - **The toolchain is in `$HOME`:** whatever `make toolchain` installed.
    Agave 4.1.2's `cargo-build-sbf` is under `~/.local/share/solana`,
    platform-tools v1.57 under `~/.cache/solana` (downloaded on first use)
    and the Anchor CLI 1.2.2 under `~/.local/bin`. The script checks the
    Agave and Anchor versions against `toolchain.env` and passes
    `--tools-version v1.57`. The Anchor CLI itself is not run:
    cargo-build-sbf is what `anchor build` runs per program, and the IDL is
    not built.
  - **Crates come from `~/.cargo`,** downloaded on a miss. Host `cargo`
    from `~/.cargo/bin` serves `cargo metadata`.
  - **One monolithic cargo run per program,** with no per-crate caching in
    Bazel. A cargo target directory outside Bazel
    (`~/.cache/pflow-solana/bazel-sbf-target`) compiles the dependencies
    once rather than once per program. Cargo's lock on it serializes the
    builds.
  - **The lock is pruned, not `--locked`.** Cargo prunes anchor/Cargo.lock
    to the one program. The script fails if the pruned lock has any package
    version the committed lock lacks.
  - **Linux x86_64 only:** `target_compatible_with`. `bazel test //...`
    elsewhere skips the builds and every test over a `.so`.
  - **Tagged `no-sandbox`, `no-remote` and `requires-network`:** never
    sandboxed, never remotely cached or uploaded.

  Measured on gir: Bazel's `pflow_erc20.so` is byte-identical to
  cargo-build-sbf on the full committed anchor/ workspace (and
  `pflow_receiver.so` likewise).
- **The `sh_test` and genrule wrappers** use the host's bash and coreutils.
- **Not covered by Bazel:** `make mutants`, the IDL, clippy and rustfmt. Cargo's `make verify` and CI's `generator` and
  `verify` jobs cover them.

## `make verify`

`make verify` runs `scripts/verify.sh` (cargo, unchanged) and then
`verify-bazel`. `verify-bazel` is `bazel test //...` when bazelisk or bazel
is on PATH; with neither it is skipped with a note, and `BAZEL=none` skips
it. `STD=ERC20` filters by tag and `BACKEND=anchor` by package. `make
bazel-test` is CI's `bazel` job (`--lockfile_mode=error`). CI's `verify` job
runs `make verify BAZEL=none`, and its `bazel` job runs the graph with the
same Solana toolchain cache.
