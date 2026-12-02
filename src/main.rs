//! `pflow-solana`: generate, check and key the Anchor workspace.
//!
//! ```text
//! pflow-solana generate [--out anchor] [--only NAME ...]
//! pflow-solana check    [--out anchor]
//! pflow-solana keys     [--out anchor]
//! pflow-solana coverage
//! ```
//!
//! `generate` writes every net (the canonical standards, then the local
//! nets) into the workspace, the realizations manifest
//! (`manifests/anchor.json`) and the README's parity table; `check`
//! regenerates all of it in memory and fails if anything on disk differs;
//! `keys` writes the derived program keypairs to `target/deploy/` for
//! `anchor build`; `coverage` prints what each trace covers and accounts
//! for every conformance vector. `--only` limits `generate` to some
//! programs (for development; `check` always covers everything).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pflow_solana::examples;
use pflow_solana::workspace::{self, Generated};
use pflow_solana::{conformance, manifest, parity};

fn usage() -> ExitCode {
    eprintln!("usage: pflow-solana generate|check|keys|coverage [--out DIR] [--only NAME ...]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        return usage();
    };
    let mut out = PathBuf::from("anchor");
    let mut only: Vec<String> = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--out" => out = PathBuf::from(args.next().unwrap_or_default()),
            "--only" => only.push(args.next().unwrap_or_default()),
            _ => return usage(),
        }
    }

    let sources = examples::all();
    let names: Vec<String> = sources
        .iter()
        .map(|s| pflow_solana::plan::crate_name(&s.net_id, &s.schema.name))
        .collect();
    if cmd == "keys" {
        return match workspace::write_keypairs(&out, &names) {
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
        };
    }

    let mut generated: Vec<Generated> = Vec::new();
    for (s, n) in sources.iter().zip(&names) {
        if cmd == "generate" && !only.is_empty() && !only.contains(n) && !only.contains(&s.net_id) {
            continue;
        }
        match workspace::generate_program(s) {
            Ok(g) => generated.push(g),
            Err(e) => {
                eprintln!("{}: {e}", s.net_id);
                return ExitCode::FAILURE;
            }
        }
    }
    let refs: Vec<&Generated> = generated.iter().collect();
    let repo = out.parent().map(Path::to_path_buf).unwrap_or_default();

    match cmd.as_str() {
        "generate" => {
            if only.is_empty() {
                if let Err(e) = workspace::write_workspace(&out, &refs) {
                    eprintln!("{e}");
                    return ExitCode::FAILURE;
                }
                if let Err(e) = write_derived(&repo, &refs) {
                    eprintln!("{e}");
                    return ExitCode::FAILURE;
                }
            } else {
                for (rel, text) in workspace::files(&refs) {
                    let p = out.join(rel);
                    if let Some(d) = p.parent() {
                        let _ = std::fs::create_dir_all(d);
                    }
                    if let Err(e) = std::fs::write(&p, text) {
                        eprintln!("{}: {e}", p.display());
                        return ExitCode::FAILURE;
                    }
                }
                println!("(--only: Anchor.toml, the harness tests, the manifest and the README were left alone)");
            }
            print_coverage(&generated);
            println!("wrote {} programs to {}", generated.len(), out.display());
            ExitCode::SUCCESS
        }
        "check" => {
            let mut stale = Vec::new();
            for (rel, text) in workspace::files(&refs) {
                if std::fs::read_to_string(out.join(&rel)).ok().as_deref() != Some(text.as_str()) {
                    stale.push(format!("{}/{rel}", out.display()));
                }
            }
            let want: Vec<String> = workspace::files(&refs)
                .into_iter()
                .map(|(r, _)| r)
                .collect();
            if let Ok(rd) = std::fs::read_dir(out.join("programs")) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().to_string();
                    if !names.contains(&n) {
                        stale.push(format!(
                            "{}/programs/{n} (no net generates it)",
                            out.display()
                        ));
                        continue;
                    }
                    let mut stack = vec![e.path()];
                    while let Some(d) = stack.pop() {
                        for f in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                            let p = f.path();
                            if p.is_dir() {
                                stack.push(p);
                            } else if let Ok(rel) = p.strip_prefix(&out) {
                                let rel = rel.display().to_string();
                                if !want.contains(&rel) {
                                    stale.push(format!("{}/{rel} (not generated)", out.display()));
                                }
                            }
                        }
                    }
                }
            }
            match derived(&refs) {
                Ok(files) => {
                    for (rel, text) in files {
                        if std::fs::read_to_string(repo.join(&rel)).ok().as_deref()
                            != Some(text.as_str())
                        {
                            stale.push(rel);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::FAILURE;
                }
            }
            if stale.is_empty() {
                println!(
                    "{}: generated code, manifest and README table are up to date with the nets",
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
        "coverage" => {
            print_coverage(&generated);
            print_traces(&generated);
            let pairs: Vec<(&pflow_solana::Plan, &pflow_tokenmodel::Schema)> = generated
                .iter()
                .map(|g| (&g.plan, &g.source.schema))
                .collect();
            match conformance::audit(&pairs) {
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

/// The files derived from all the programs: the realizations manifest and
/// the README with its parity table.
fn derived(programs: &[&Generated]) -> Result<Vec<(String, String)>, String> {
    let readme = std::fs::read_to_string("README.md").map_err(|e| format!("README.md: {e}"))?;
    Ok(vec![
        (
            manifest::PATH.to_string(),
            workspace::pretty_canonical(&manifest::manifest(programs)?),
        ),
        (
            "README.md".to_string(),
            parity::splice(&readme, &parity::table(programs))?,
        ),
    ])
}

fn write_derived(repo: &Path, programs: &[&Generated]) -> Result<(), String> {
    for (rel, text) in derived(programs)? {
        let p = repo.join(&rel);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

fn print_coverage(generated: &[Generated]) {
    for g in generated {
        println!(
            "{} ({}, {} steps)",
            g.plan.crate_name, g.plan.net_id, g.steps
        );
        for a in &g.plan.actions {
            let ok = g.coverage.ok.get(&a.id).copied().unwrap_or(0);
            let refused: Vec<String> = g
                .coverage
                .refused
                .get(&a.id)
                .map(|m| m.iter().map(|(k, v)| format!("{k} x{v}")).collect())
                .unwrap_or_default();
            println!("  {:<28} ok x{ok:<3} refused: {}", a.id, refused.join(", "));
        }
        for (id, (expr, checked, broken, why)) in &g.coverage.constraints {
            let verdict = match (why, broken.first()) {
                (Some(why), _) => format!("not checked ({why})"),
                (None, None) => format!("holds in all {checked} markings"),
                (None, Some(first)) => format!(
                    "BROKEN by the net in {} of {checked} markings, first at step {first}",
                    broken.len()
                ),
            };
            println!("  constraint {id:<14} {expr}: {verdict}");
        }
    }
}

fn print_traces(generated: &[Generated]) {
    println!("conformance v6 traces ({}):", conformance::suite());
    for g in generated {
        let t = &g.trace_tally;
        if t.traces == 0 {
            continue;
        }
        println!(
            "  {:<32} {} traces, {} steps: {} valid, {} refused, {} not a call, {} disagreements, {} invariants",
            g.plan.crate_name, t.traces, t.steps, t.valid, t.refused, t.not_a_call, t.disagreements, t.invariants
        );
    }
}

fn print_conformance(a: &conformance::Audit) {
    let run: usize = a.run.values().map(Vec::len).sum();
    let ne: usize = a.not_encodable.values().map(Vec::len).sum();
    let skipped: usize = a.skipped.values().map(Vec::len).sum();
    println!(
        "conformance vectors ({}, {}): {run} run, {ne} not encodable as a call, {skipped} skipped",
        conformance::suite(),
        conformance::VECTORS_SOURCE
    );
    for (program, names) in &a.run {
        let ne = a.not_encodable.get(program).map(Vec::len).unwrap_or(0);
        println!("  {program:<32} runs {:<3} not encodable {ne}", names.len());
    }
    for ((category, reason), names) in &a.skipped {
        println!("  skipped x{} ({category}): {reason}", names.len());
    }
    if !a.disagreements.is_empty() {
        println!(
            "  disagreeing with the vectors (listed): {}",
            a.disagreements.join(", ")
        );
    }
}
