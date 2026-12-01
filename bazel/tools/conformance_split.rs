//! Cuts the conformance vectors (`testdata/conformance.json`) into one file
//! per net, for Bazel's per-standard targets (`//backends/anchor:split`;
//! docs/bazel.md):
//!
//! ```text
//! conformance_split testdata/conformance.json pflow/ERC20=out/ERC20.json ...
//! ```
//!
//! A slice is [`pflow_solana::conformance::slice`]: the file's `version`,
//! that one net and its guards, initial markings and firings, byte for byte
//! as pflow-rs's `conformance_split` writes it. The generator names each
//! slice's sha256 in the program's `pflow/conformance.json`, and
//! `<Name>_conformance` checks the two agree.
//!
//! It fails unless the nets named are exactly the file's: a net added to the
//! vectors without a Bazel target (pflow-rs's standards.bzl at the pinned
//! rev) breaks the build instead of going untested.
use std::collections::BTreeMap;

use serde_json::Value;

fn main() {
    if let Err(e) = run(std::env::args().skip(1).collect()) {
        eprintln!("conformance_split: {e}");
        std::process::exit(1);
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let (input, specs) = args
        .split_first()
        .filter(|(_, s)| !s.is_empty())
        .ok_or("usage: conformance_split FILE NET=OUT...")?;
    let mut outs = BTreeMap::new();
    for s in specs {
        let (net, out) = s
            .split_once('=')
            .filter(|(a, b)| !a.is_empty() && !b.is_empty())
            .ok_or_else(|| format!("bad argument {s:?}: want NET=OUT"))?;
        if outs.insert(net.to_string(), out.to_string()).is_some() {
            return Err(format!("net {net} named twice"));
        }
    }
    let bytes = std::fs::read(input).map_err(|e| format!("{input}: {e}"))?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{input}: {e}"))?;
    let nets = doc["nets"].as_object().ok_or("no \"nets\" object")?;
    let missing: Vec<_> = nets.keys().filter(|k| !outs.contains_key(*k)).collect();
    let extra: Vec<_> = outs.keys().filter(|k| !nets.contains_key(*k)).collect();
    if !missing.is_empty() || !extra.is_empty() {
        return Err(format!(
            "the nets named differ from the file's: not named {missing:?}, not in the file {extra:?} \
             (pflow-rs's standards.bzl at the pinned rev, or testdata/conformance.json, is out of step)"
        ));
    }
    for (net, out) in &outs {
        let text = pflow_solana::conformance::slice(&doc, net)?;
        std::fs::write(out, text).map_err(|e| format!("{out}: {e}"))?;
    }
    Ok(())
}
