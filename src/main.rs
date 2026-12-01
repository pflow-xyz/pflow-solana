//! `pflow-solana`: generate, check and key the Anchor workspace.
//!
//! ```text
//! pflow-solana generate [--out anchor] [--schema net.json ...]
//! pflow-solana check    [--out anchor] [--schema net.json ...]
//! pflow-solana keys     [--out anchor]
//! pflow-solana coverage
//! ```
//!
//! `coverage` also accounts for pflow-cel's conformance vectors: which
//! program runs each one, and which are skipped and why.
//!
//! `generate` writes every example (and any `--schema` file, a
//! tokenmodel schema as JSON) into the workspace; `check` regenerates in
//! memory and fails if anything on disk differs; `keys` writes the derived
//! program keypairs to `target/deploy/` for `anchor build`.

use std::path::PathBuf;
use std::process::ExitCode;

use pflow_solana::examples;
use pflow_solana::workspace::{self, Generated};
use pflow_tokenmodel::Schema;

fn usage() -> ExitCode {
    eprintln!("usage: pflow-solana generate|check|keys|coverage [--out DIR] [--schema FILE ...]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        return usage();
    };
    let mut out = PathBuf::from("anchor");
    let mut extra: Vec<PathBuf> = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--out" => out = PathBuf::from(args.next().unwrap_or_default()),
            "--schema" => extra.push(PathBuf::from(args.next().unwrap_or_default())),
            _ => return usage(),
        }
    }

    let mut schemas: Vec<Schema> = examples::all();
    for p in &extra {
        let text = match std::fs::read_to_string(p) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("{}: {e}", p.display());
                return ExitCode::FAILURE;
            }
        };
        match serde_json::from_str::<Schema>(&text) {
            Ok(s) => schemas.push(s),
            Err(e) => {
                eprintln!("{}: not a tokenmodel schema: {e}", p.display());
                return ExitCode::FAILURE;
            }
        }
    }

    let mut generated: Vec<Generated> = Vec::new();
    for s in &schemas {
        match workspace::generate_program(s) {
            Ok(g) => generated.push(g),
            Err(e) => {
                eprintln!("{}: {e}", s.name);
                return ExitCode::FAILURE;
            }
        }
    }
    let refs: Vec<&Generated> = generated.iter().collect();
    let names: Vec<String> = generated
        .iter()
        .map(|g| g.plan.crate_name.clone())
        .collect();

    match cmd.as_str() {
        "generate" => {
            if let Err(e) = workspace::write_workspace(&out, &refs) {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
            print_coverage(&generated);
            println!("wrote {} programs to {}", generated.len(), out.display());
            ExitCode::SUCCESS
        }
        "check" => {
            let tmp =
                std::env::temp_dir().join(format!("pflow-solana-check-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp);
            if let Err(e) = workspace::write_workspace(&tmp, &refs) {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
            let stale = diff_tree(&tmp, &out);
            let _ = std::fs::remove_dir_all(&tmp);
            if stale.is_empty() {
                println!(
                    "{}: generated code is up to date with the nets",
                    out.display()
                );
                ExitCode::SUCCESS
            } else {
                for s in &stale {
                    eprintln!("stale: {s}");
                }
                eprintln!("run `make generate` and commit the result");
                ExitCode::FAILURE
            }
        }
        "keys" => match workspace::write_keypairs(&out, &names) {
            Ok(()) => {
                for n in &names {
                    println!("{n} = {}", workspace::program_id(n));
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        "coverage" => {
            print_coverage(&generated);
            match pflow_solana::conformance::audit() {
                Ok(a) => {
                    print_conformance(&a);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("conformance vectors:\n{e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => usage(),
    }
}

/// Files under `want` whose copy under `have` is missing or different.
fn diff_tree(want: &std::path::Path, have: &std::path::Path) -> Vec<String> {
    let mut stale = Vec::new();
    let mut stack = vec![want.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let rel = p.strip_prefix(want).unwrap();
            let theirs = std::fs::read(have.join(rel)).ok();
            if theirs.as_deref() != std::fs::read(&p).ok().as_deref() {
                stale.push(rel.display().to_string());
            }
        }
    }
    stale.sort();
    stale
}

fn print_coverage(generated: &[Generated]) {
    for g in generated {
        let steps: usize = g.coverage.ok.values().sum::<usize>()
            + g.coverage
                .refused
                .values()
                .flat_map(|m| m.values())
                .sum::<usize>();
        println!("{} ({} steps)", g.plan.crate_name, steps);
        for a in &g.plan.actions {
            let ok = g.coverage.ok.get(&a.id).copied().unwrap_or(0);
            let refused: Vec<String> = g
                .coverage
                .refused
                .get(&a.id)
                .map(|m| m.iter().map(|(k, v)| format!("{k} x{v}")).collect())
                .unwrap_or_default();
            println!("  {:<24} ok x{ok:<3} refused: {}", a.id, refused.join(", "));
        }
        for c in &g.coverage.constraints {
            let verdict = match (&c.unchecked, c.broken_at.first()) {
                (Some(why), _) => format!("not checked ({why})"),
                (None, None) => format!("holds in all {} states", c.checked),
                (None, Some(first)) => format!(
                    "BROKEN by the net in {} of {} states, first at step {first}",
                    c.broken_at.len(),
                    c.checked
                ),
            };
            println!("  constraint {:<14} {}: {verdict}", c.id, c.expr);
        }
    }
}

fn print_conformance(a: &pflow_solana::conformance::Audit) {
    let run: usize = a.run.values().map(Vec::len).sum();
    let skipped: usize = a.skipped.values().map(Vec::len).sum();
    println!(
        "pflow-cel conformance vectors ({}): {run} run, {skipped} skipped",
        pflow_solana::conformance::VECTORS_SOURCE
    );
    for (program, names) in &a.run {
        println!("  {program:<24} runs {}", names.len());
    }
    for ((category, reason), names) in &a.skipped {
        println!("  skipped x{} ({category}): {reason}", names.len());
    }
    if !a.disagreements.is_empty() {
        println!(
            "  run, listed as disagreeing with pflow-cel: {}",
            a.disagreements.join(", ")
        );
    }
}
