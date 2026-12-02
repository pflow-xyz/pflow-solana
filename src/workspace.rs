//! Writes the Anchor workspace: one program crate per net with its spec,
//! trace and conformance cases, the shared LiteSVM harness, the mock
//! receiver program, and the workspace files.
//!
//! Program ids are derived, not random: the keypair of program `name` is
//! the ed25519 key whose 32-byte seed is
//! `sha256("pflow-solana localnet program id v1: " + name)`. Generation is
//! then a pure function of the net, so `make check` can regenerate and diff,
//! and `anchor build`'s program-id check passes once [`write_keypairs`] has
//! put the keypair in `target/deploy/`. The price is that anyone can derive
//! these keypairs, which is why these programs are for localnet only.

use std::fs;
use std::path::Path;

use ed25519_dalek::SigningKey;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::codegen;
use crate::conformance;
use crate::examples::Source;
use crate::plan::Plan;
use crate::spec;
use crate::trace::{self, Coverage};

/// Pinned toolchain, also in `toolchain.env` (kept in step by a test).
pub const ANCHOR_VERSION: &str = "1.2.2";
pub const SOLANA_VERSION: &str = "4.1.2";

/// The shared LiteSVM harness and the mock receiver program, verbatim.
pub const HARNESS_LIB: &str = include_str!("../templates/harness.rs");
pub const RECEIVER_LIB: &str = include_str!("../templates/receiver.rs");

/// The steps a trace walks: at least this many per action (and 200), more
/// until every action has been accepted and refused.
pub const STEPS_PER_ACTION: usize = 25;
pub const MIN_STEPS: usize = 200;

pub fn program_keypair(name: &str) -> SigningKey {
    let mut h = Sha256::new();
    h.update(b"pflow-solana localnet program id v1: ");
    h.update(name.as_bytes());
    let seed: [u8; 32] = h.finalize().into();
    SigningKey::from_bytes(&seed)
}

pub fn program_id(name: &str) -> String {
    bs58::encode(program_keypair(name).verifying_key().as_bytes()).into_string()
}

/// The Solana CLI keypair file format: 64 bytes, secret then public.
pub fn keypair_json(name: &str) -> String {
    let k = program_keypair(name);
    let mut bytes = k.to_bytes().to_vec();
    bytes.extend_from_slice(k.verifying_key().as_bytes());
    serde_json::to_string(&bytes).unwrap()
}

/// One generated program, everything that goes on disk for it.
pub struct Generated {
    pub source: Source,
    pub plan: Plan,
    pub lib_rs: String,
    pub rt_rs: String,
    pub cargo_toml: String,
    pub spec_json: String,
    pub trace_json: String,
    /// The conformance vectors of this net, as cases (`None` when the
    /// vectors have no firing of it).
    pub conformance_json: Option<String>,
    pub cases: Vec<conformance::Case>,
    /// Conformance v6's traces of this net, replayed from genesis
    /// (`None` when the vectors have none of it), and what they came to.
    pub traces_json: Option<String>,
    pub trace_tally: conformance::TraceTally,
    pub coverage: Coverage,
    pub steps: usize,
}

/// Pretty JSON with a trailing newline.
pub fn pretty(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap();
    s.push('\n');
    s
}

/// A trace: its header pretty, one line per step.
fn trace_text(t: &Value) -> String {
    let mut head = t.clone();
    let steps = head
        .as_object_mut()
        .unwrap()
        .remove("steps")
        .unwrap_or(Value::Null);
    let mut s = serde_json::to_string_pretty(&head).unwrap();
    s.truncate(s.len() - 2);
    s.push_str(",\n  \"steps\": [\n");
    let lines: Vec<String> = steps
        .as_array()
        .unwrap()
        .iter()
        .map(|x| format!("    {}", serde_json::to_string(x).unwrap()))
        .collect();
    s.push_str(&lines.join(",\n"));
    s.push_str("\n  ]\n}\n");
    s
}

pub fn generate_program(source: &Source) -> Result<Generated, String> {
    let schema = &source.schema;
    let plan = Plan::new(schema, &source.net_id, &source.element_refs)?;
    let id = program_id(&plan.crate_name);
    let prog = codegen::generate(&plan, &id)?;
    let min = (STEPS_PER_ACTION * plan.actions.len()).max(MIN_STEPS);
    let (trace, coverage) = trace::trace(&plan, schema, min)?;
    let steps = trace["steps"].as_array().map(Vec::len).unwrap_or(0);
    let (conformance_json, cases) = match conformance::cases(&plan, schema)? {
        Some((j, c)) => (Some(j), c),
        None => (None, Vec::new()),
    };
    let (traces_json, trace_tally) = match conformance::traces(&plan, schema)? {
        Some((j, t)) => (Some(j), t),
        None => (None, conformance::TraceTally::default()),
    };
    Ok(Generated {
        lib_rs: prog.lib_rs,
        rt_rs: prog.rt_rs,
        cargo_toml: program_cargo_toml(&plan),
        spec_json: pretty(&spec::spec(&plan, &id)),
        trace_json: trace_text(&trace),
        conformance_json,
        cases,
        traces_json,
        trace_tally,
        coverage,
        steps,
        plan,
        source: source.clone(),
    })
}

fn program_cargo_toml(plan: &Plan) -> String {
    format!(
        r#"# Generated by {gen}. Do not edit.
[package]
name = "{name}"
version = "0.1.0"
description = "Anchor program generated by pflow-solana from the pflow net `{net}`"
license = "MIT"
edition.workspace = true
rust-version.workspace = true
publish = false

[lib]
crate-type = ["cdylib", "lib"]
name = "{name}"

[features]
default = []
cpi = ["no-entrypoint"]
no-entrypoint = []
no-log-ix-name = []
idl-build = ["anchor-lang/idl-build"]
anchor-debug = []
custom-heap = []
custom-panic = []

[dependencies]
anchor-lang = "{anchor}"
# ERC-2612's EIP-712 digest (keccak256); the sol_keccak256 syscall on chain.
solana-keccak-hasher = "3.1"

[lints.rust]
unexpected_cfgs = {{ level = "warn", check-cfg = ['cfg(target_os, values("solana"))'] }}
"#,
        gen = codegen::GENERATOR,
        name = plan.crate_name,
        net = plan.net_id,
        anchor = ANCHOR_VERSION,
    )
}

fn anchor_toml(programs: &[&Generated]) -> String {
    let mut s = format!(
        r#"# Generated by {gen}. Do not edit.
# LOCALNET ONLY: the program ids below come from publicly derivable keypairs.
skip_local_validator = true

[toolchain]
anchor_version = "{anchor}"
solana_version = "{solana}"

[features]
resolution = true
skip-lint = false

[programs.localnet]
"#,
        gen = codegen::GENERATOR,
        anchor = ANCHOR_VERSION,
        solana = SOLANA_VERSION,
    );
    for g in programs {
        s.push_str(&format!(
            "{} = \"{}\"\n",
            g.plan.crate_name,
            program_id(&g.plan.crate_name)
        ));
    }
    s.push_str(
        r#"
[provider]
cluster = "localnet"
wallet = "~/.config/solana/id.json"

[scripts]
test = "cargo test -p pflow_harness"

[hooks]
"#,
    );
    s
}

const WORKSPACE_CARGO_TOML: &str = r#"# Generated by pflow-solana. Do not edit.
[workspace]
members = [
    "programs/*",
    "harness",
    "receiver",
]
resolver = "2"

[workspace.package]
edition = "2021"
rust-version = "1.89.0"

[profile.release]
overflow-checks = true
lto = "fat"
codegen-units = 1
[profile.release.build-override]
opt-level = 3
incremental = false
codegen-units = 1
"#;

const HARNESS_CARGO_TOML: &str = r#"# Generated by pflow-solana. Do not edit.
[package]
name = "pflow_harness"
version = "0.1.0"
description = "LiteSVM harness: every generated program against its net's trace and the conformance vectors"
license = "MIT"
edition.workspace = true
rust-version.workspace = true
publish = false

[dependencies]
# Cargo.lock pins LiteSVM's Rust-1.89-compatible dependency graph.
litesvm = { version = "0.15.0", features = ["precompiles"] }
solana-message = "4"
solana-transaction = "4"
solana-signer = "3"
solana-keypair = "3"
solana-account = "4"
solana-instruction = "3"
solana-pubkey = { version = "4", features = ["curve25519"] }
solana-clock = "3"
solana-keccak-hasher = "3.1"
serde_json = "1"
base64 = "0.22"
sha2 = "0.10"
"#;

const HARNESS_TESTS_HEAD: &str = r#"//! One test per generated program: its net's trace and its conformance
//! cases, in LiteSVM. Generated by pflow-solana. Do not edit.

"#;

fn harness_tests(programs: &[&Generated]) -> String {
    let mut s = HARNESS_TESTS_HEAD.to_string();
    for g in programs {
        s.push_str(&format!(
            "#[test]\nfn {n}() {{\n    pflow_harness::run(\"{n}\");\n}}\n\n",
            n = g.plan.crate_name
        ));
    }
    s.pop();
    s
}

const RECEIVER_CARGO_TOML: &str = r#"# Generated by pflow-solana. Do not edit.
[package]
name = "pflow_receiver"
version = "0.1.0"
description = "A mock receiver hook for the tests: accepts or refuses, as the harness patches it"
license = "MIT"
edition.workspace = true
rust-version.workspace = true
publish = false

[lib]
crate-type = ["cdylib", "lib"]

[features]
custom-heap = []
custom-panic = []

[dependencies]
solana-program-entrypoint = "3"
solana-account-info = "3"
solana-pubkey = "3"
solana-program-error = "3"
solana-cpi = "3"

[lints.rust]
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(target_os, values("solana"))'] }
"#;

const RUST_TOOLCHAIN_TOML: &str = r#"[toolchain]
channel = "1.89.0"
components = ["rustfmt", "clippy"]
profile = "minimal"
"#;

const GITIGNORE: &str =
    ".anchor\n.DS_Store\ntarget\n**/*.rs.bk\nnode_modules\ntest-ledger\n.surfpool\n";

fn write(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(path, contents).map_err(|e| format!("{}: {e}", path.display()))
}

/// Every file of the workspace, relative to its root. `Cargo.lock` is not
/// among them: it is resolved once and committed.
pub fn files(programs: &[&Generated]) -> Vec<(String, String)> {
    let mut out = vec![
        ("Anchor.toml".to_string(), anchor_toml(programs)),
        ("Cargo.toml".to_string(), WORKSPACE_CARGO_TOML.to_string()),
        (
            "rust-toolchain.toml".to_string(),
            RUST_TOOLCHAIN_TOML.to_string(),
        ),
        (".gitignore".to_string(), GITIGNORE.to_string()),
        (
            "harness/Cargo.toml".to_string(),
            HARNESS_CARGO_TOML.to_string(),
        ),
        ("harness/src/lib.rs".to_string(), HARNESS_LIB.to_string()),
        (
            "harness/tests/programs.rs".to_string(),
            harness_tests(programs),
        ),
        (
            "receiver/Cargo.toml".to_string(),
            RECEIVER_CARGO_TOML.to_string(),
        ),
        ("receiver/src/lib.rs".to_string(), RECEIVER_LIB.to_string()),
    ];
    for g in programs {
        let dir = format!("programs/{}", g.plan.crate_name);
        out.push((format!("{dir}/Cargo.toml"), g.cargo_toml.clone()));
        out.push((format!("{dir}/src/lib.rs"), g.lib_rs.clone()));
        out.push((format!("{dir}/src/rt.rs"), g.rt_rs.clone()));
        out.push((format!("{dir}/pflow/spec.json"), g.spec_json.clone()));
        out.push((format!("{dir}/pflow/trace.json"), g.trace_json.clone()));
        if let Some(c) = &g.conformance_json {
            out.push((format!("{dir}/pflow/conformance.json"), c.clone()));
        }
        if let Some(c) = &g.traces_json {
            out.push((format!("{dir}/pflow/traces.json"), c.clone()));
        }
    }
    out
}

/// Writes the whole workspace under `root` (the repo's `anchor/`), and
/// removes program directories no net generates any more.
pub fn write_workspace(root: &Path, programs: &[&Generated]) -> Result<(), String> {
    let names: Vec<&str> = programs
        .iter()
        .map(|g| g.plan.crate_name.as_str())
        .collect();
    if let Ok(rd) = fs::read_dir(root.join("programs")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !names.contains(&n.as_str()) {
                fs::remove_dir_all(e.path()).map_err(|e| format!("{n}: {e}"))?;
            }
        }
    }
    for n in &names {
        let dir = root.join("programs").join(n);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
    }
    for (rel, text) in files(programs) {
        write(&root.join(rel), &text)?;
    }
    Ok(())
}

/// Puts each program's keypair where `anchor build` looks for it.
pub fn write_keypairs(root: &Path, names: &[String]) -> Result<(), String> {
    for n in names {
        write(
            &root.join("target/deploy").join(format!("{n}-keypair.json")),
            &keypair_json(n),
        )?;
    }
    Ok(())
}

/// Canonical JSON: keys sorted bytewise at every level, two-space indent,
/// one trailing newline (the contract-manifest format's rule), whatever
/// serde_json's map features are.
pub fn pretty_canonical(v: &Value) -> String {
    fn w(out: &mut String, v: &Value, depth: usize) {
        let pad = |n: usize| "  ".repeat(n);
        match v {
            Value::Array(a) if a.is_empty() => out.push_str("[]"),
            Value::Array(a) => {
                out.push_str("[\n");
                for (i, x) in a.iter().enumerate() {
                    out.push_str(&pad(depth + 1));
                    w(out, x, depth + 1);
                    if i + 1 < a.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&pad(depth));
                out.push(']');
            }
            Value::Object(m) if m.is_empty() => out.push_str("{}"),
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push_str("{\n");
                for (i, k) in keys.iter().enumerate() {
                    out.push_str(&pad(depth + 1));
                    out.push_str(&serde_json::to_string(k).unwrap());
                    out.push_str(": ");
                    w(out, &m[k.as_str()], depth + 1);
                    if i + 1 < keys.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&pad(depth));
                out.push('}');
            }
            s => out.push_str(&serde_json::to_string(s).unwrap()),
        }
    }
    let mut out = String::new();
    w(&mut out, v, 0);
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_ids_are_stable() {
        assert_eq!(program_id("erc20"), program_id("erc20"));
        assert_ne!(program_id("erc20"), program_id("erc721"));
        let kp: Vec<u8> = serde_json::from_str(&keypair_json("erc20")).unwrap();
        assert_eq!(kp.len(), 64);
        assert_eq!(bs58::encode(&kp[32..]).into_string(), program_id("erc20"));
    }

    #[test]
    fn toolchain_env_matches() {
        let env = include_str!("../toolchain.env");
        assert!(env.contains(&format!("ANCHOR_VERSION={ANCHOR_VERSION}")));
        assert!(env.contains(&format!("SOLANA_VERSION={SOLANA_VERSION}")));
    }
}
