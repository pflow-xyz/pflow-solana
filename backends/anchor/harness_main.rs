//! The one binary behind every `//backends/anchor:<Name>_test` and
//! `:<Name>_conformance` (docs/bazel.md). Each target runs it with its own
//! data and environment, so a standard's row re-runs only when its own
//! inputs change:
//!
//! - `PFLOW_PROGRAM`: the program (`pflow_erc20`);
//! - `PFLOW_PART`: `trace` (the net's reference trace, step by step, in
//!   LiteSVM: `pflow_harness::trace`), `conformance` (each vector of the
//!   standard's slice from its own `marking_in`: `pflow_harness::conformance`)
//!   or `run` (both, for the local nets' programs: `pflow_harness::run`);
//! - `PFLOW_ANCHOR_DIR`, `PFLOW_DEPLOY_DIR`: where the generated
//!   `programs/<program>/pflow/` and the compiled `.so`s are (read by the
//!   harness);
//! - for `conformance`, `PFLOW_NET` and `PFLOW_VECTORS_SLICE`: the net id
//!   and its slice of `testdata/conformance.json` (`//backends/anchor:split`).
//!   The program's `pflow/conformance.json` must name exactly that slice's
//!   sha256, and hold one case per firing in it.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn var(k: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set (run it through its Bazel target)"))
}

fn main() {
    let program = var("PFLOW_PROGRAM");
    match var("PFLOW_PART").as_str() {
        "trace" => pflow_harness::trace(&program),
        "conformance" => {
            slice_check(&program);
            pflow_harness::conformance(&program);
        }
        // A local net's program (not a row of the matrix): both halves, as
        // cargo's anchor/harness/tests/programs.rs runs every program.
        "run" => pflow_harness::run(&program),
        other => panic!("PFLOW_PART={other}: want trace, conformance or run"),
    }
}

/// The program's cases are its standard's slice of the vectors: the sha256
/// the generator recorded is the slice's, and every firing is a case.
fn slice_check(program: &str) {
    let net = var("PFLOW_NET");
    let path = var("PFLOW_VECTORS_SLICE");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let sha: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    let file = PathBuf::from(var("PFLOW_ANCHOR_DIR"))
        .join("programs")
        .join(program)
        .join("pflow/conformance.json");
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display())),
    )
    .unwrap();
    if doc["slices_sha256"] != json!({ net.as_str(): sha }) {
        panic!(
            "{}: slices_sha256 is {}, but {net}'s slice of the vectors has sha256 {sha}: \
             the program was generated from other vectors (make generate)",
            file.display(),
            doc["slices_sha256"]
        );
    }
    let slice: Value = serde_json::from_slice(&bytes).unwrap();
    let firings: BTreeSet<&str> = slice["firings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    let cases: BTreeSet<&str> = doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    if firings != cases {
        panic!(
            "{}: cases {:?} are not {net}'s firings {:?}",
            file.display(),
            cases.difference(&firings).collect::<Vec<_>>(),
            firings.difference(&cases).collect::<Vec<_>>()
        );
    }
    println!("{program}: {} vectors, {net}'s slice (sha256 {sha})", firings.len());
}
