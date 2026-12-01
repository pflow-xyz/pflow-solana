//! The anchor realizations manifest for the pflow ontology's contract graph:
//! format `pflow-contract-manifest`, version 1.2, kind `realizations`
//! (stackdump/ontology-pflow-xyz `docs/contract-manifest.md`).
//!
//! One entry per canonical standard. Each element of the standard (its id
//! from `pflow_tokenmodel::standards::element_ids`) is mapped to what the
//! generator emitted for it: a place to its account (`anchor.account`), a
//! transition to its instruction and the harness test that runs it, a
//! guard, a guard clause or an access modifier to its checks
//! (`anchor.require`, with the code), an event to its `#[event]`; (1.2) a
//! view, and an ERC-165 interface `supports_interface` reports, to its
//! read-only instruction (`anchor.view`), an arc to the account update its
//! instruction makes (`anchor.statement`), and a role to its id, as the
//! bytes the program writes (`anchor.constant`). A realization is only
//! written when the generated source is seen to contain it; every other
//! element is a gap, with the reason (the constraints, which the harness
//! traces check and the programs do not). What the programs emit that no element accounts for (`initialize`,
//! the marking account, the fixed errors) is listed as an extra, and the
//! conformance vectors each program ran, with their results, are listed per
//! net. `standards_sha256` is the sha256 of the ontology's standards dump,
//! pflow-rs's `crates/pflow-contract-manifest/manifests/standards.json`
//! (`pflow_contract_manifest::standards()`, canonical), at the rev
//! `Cargo.toml` pins.
//!
//! `manifests/anchor.json` is committed; `make check` regenerates it and
//! fails on any difference.

use pflow_tokenmodel::{standards, ArcType, Kind};
use serde_json::{json, Value};

use crate::codegen;
use crate::conformance;
use crate::plan::{EventPlan, StatePlan};
use crate::types::StateTy;
use crate::workspace::Generated;

pub const PATH: &str = "manifests/anchor.json";

fn file_of(g: &Generated) -> String {
    format!("anchor/programs/{}/src/lib.rs", g.plan.crate_name)
}

fn row(element: String, kind: &str, symbol: String, text: Option<String>) -> Value {
    json!({"element": element, "artifact_kind": kind, "symbol": symbol, "text": text})
}

fn extra(attached: String, kind: &str, symbol: String, note: &str) -> Value {
    json!({"attached_to": attached, "artifact_kind": kind, "symbol": symbol, "text": null, "note": note})
}

fn account_symbol(g: &Generated, s: &StatePlan) -> String {
    match &s.ty {
        StateTy::Map { .. } => format!("{}.{}", g.plan.crate_name, codegen::entry_ty(&s.id)),
        _ => format!("{}.Marking.{}", g.plan.crate_name, s.field),
    }
}

/// The lines of the generated handler for one check: its `let` and the
/// first line that fails with its error (logging the error's arguments).
fn check_text(lib: &str, fn_name: &str, var: &str) -> Option<String> {
    let start = lib.find(&format!("pub fn {fn_name}<'info>("))?;
    let body = &lib[start..];
    let end = body.find("\n    }\n").unwrap_or(body.len());
    let lines: Vec<&str> = body[..end].lines().map(str::trim).collect();
    let def = lines
        .iter()
        .find(|l| l.starts_with(&format!("let {var}: Option<bool>")))?;
    let fail = lines.iter().find(|l| {
        l.starts_with(&format!("if {var} != Some(true) {{ msg!("))
            || l.starts_with(&format!("if {var} == Some(false) {{ msg!("))
    })?;
    Some(format!("{def}\n{fail}"))
}

/// The format version the manifest is written in (`"version": 1.2`).
pub const VERSION: f64 = 1.2;

/// The sha256 of the ontology's standards dump (pflow-contract-manifest's
/// `standards.json`), which the manifest is made against.
pub fn standards_sha256() -> String {
    let std = pflow_contract_manifest::to_canonical(&pflow_contract_manifest::standards());
    conformance::sha256_hex(std.as_bytes())
}

/// The trimmed lines of the handler `fn_name`'s body.
fn handler_lines<'a>(lib: &'a str, fn_name: &str) -> Vec<&'a str> {
    let Some(start) = lib.find(&format!("pub fn {fn_name}<'info>(")) else {
        return Vec::new();
    };
    let body = &lib[start..];
    let end = body.find("\n    }\n").unwrap_or(body.len());
    body[..end].lines().map(str::trim).collect()
}

/// The source of one arc in its instruction: the `n`-th (0-based) comment
/// that starts it, and the line that updates the account, if any.
fn arc_text(
    lines: &[&str],
    starts: &dyn Fn(&str) -> bool,
    n: usize,
    update: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let i = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| starts(l))
        .nth(n)?
        .0;
    let mut text = vec![lines[i]];
    if let Some(u) = lines[i + 1..]
        .iter()
        .take(4)
        .take_while(|l| !l.starts_with("//"))
        .find(|l| update(l))
    {
        text.push(u);
    }
    Some(text.join("\n"))
}

/// A role id (`0x` and 64 hex digits) as the program writes it:
/// `[159u8, 45u8, ...]`.
fn role_literal(id: &str) -> Option<String> {
    let hex = id.strip_prefix("0x")?;
    if hex.len() != 64 {
        return None;
    }
    let bytes: Option<Vec<String>> = (0..32)
        .map(|i| {
            u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
                .ok()
                .map(|b| b.to_string())
        })
        .collect();
    Some(format!("[{}u8]", bytes?.join("u8, ")))
}

fn net_entry(g: &Generated) -> Result<Value, String> {
    let net = &g.plan.net_id;
    let schema = &g.source.schema;
    let lib = &g.lib_rs;
    let cn = &g.plan.crate_name;
    let id = |kind: &str, local: &str| format!("{net}#{kind}:{local}");
    let mut realizations = Vec::new();
    let mut extras = Vec::new();
    let mut gaps = Vec::new();
    let seen = |needle: &str| lib.contains(needle);

    for s in &g.plan.states {
        let needle = match &s.ty {
            StateTy::Map { .. } => format!("pub struct {} {{", codegen::entry_ty(&s.id)),
            _ => format!("    pub {}: ", s.field),
        };
        if seen(&needle) {
            realizations.push(row(
                id("place", &s.id),
                "anchor.account",
                account_symbol(g, s),
                None,
            ));
        } else {
            gaps.push(json!({"element": id("place", &s.id), "reason": "no account field found in the source"}));
        }
    }
    for a in &g.plan.actions {
        let t = id("transition", &a.id);
        let f = a.fn_name.trim_start_matches("r#");
        if seen(&format!("pub fn {}<'info>(", a.fn_name)) {
            realizations.push(row(
                t.clone(),
                "anchor.instruction",
                format!("{cn}.{f}"),
                None,
            ));
            realizations.push(row(
                t.clone(),
                "anchor.test",
                format!("anchor/harness/tests/programs.rs::{cn}"),
                None,
            ));
        } else {
            gaps.push(json!({"element": t, "reason": "no instruction found in the source"}));
        }
        if !a.clauses.is_empty() {
            let mut all = Vec::new();
            for (n, c) in a.clauses.iter().enumerate() {
                let var = format!("g{}", n + 1);
                let el = id("clause", &format!("{}/{}", a.id, n + 1));
                match check_text(lib, &a.fn_name, &var) {
                    Some(text) => {
                        all.push(text.clone());
                        realizations.push(row(
                            el.clone(),
                            "anchor.require",
                            format!("{cn}.{f}.{var}"),
                            Some(text),
                        ));
                        extras.push(extra(
                            el,
                            "anchor.error",
                            format!("{cn}.PflowError.{}", c.error),
                            "the error this clause fails with",
                        ));
                    }
                    None => {
                        gaps.push(json!({"element": el, "reason": "no check found in the source"}))
                    }
                }
            }
            if all.len() == a.clauses.len() {
                realizations.push(row(
                    id("guard", &a.id),
                    "anchor.require",
                    format!("{cn}.{f}.guard"),
                    Some(all.join("\n")),
                ));
            }
        }
        // Clauses that check the caller (`acl::clause_rules`): the ACL rule
        // is the clause's own check.
        let action = schema.action_by_id(&a.id).ok_or("no such action")?;
        for rule in pflow_tokenmodel::acl::clause_rules(schema, action) {
            let n = rule.index;
            let el = id("acl", &format!("{}/{}", a.id, n));
            let var = format!("g{n}");
            match check_text(lib, &a.fn_name, &var) {
                Some(text) => realizations.push(row(
                    el,
                    "anchor.require",
                    format!("{cn}.{f}.{var}"),
                    Some(text),
                )),
                None => gaps.push(json!({"element": el, "reason": "no check found in the source"})),
            }
        }
        if let Some(acc) = &a.access {
            let el = id("acl", &format!("{}/{}", a.id, acc.modifier));
            match check_text(lib, &a.fn_name, "access") {
                Some(text) => {
                    realizations.push(row(
                        el.clone(),
                        "anchor.require",
                        format!("{cn}.{f}.access"),
                        Some(text),
                    ));
                    extras.push(extra(
                        el,
                        "anchor.error",
                        format!("{cn}.PflowError.{}", acc.error),
                        "the OpenZeppelin error the access check fails with",
                    ));
                }
                None => gaps
                    .push(json!({"element": el, "reason": "no access check found in the source"})),
            }
        }
    }
    for e in &schema.events {
        let name = crate::types::camel(&e.id);
        let el = id("event", &e.id);
        if seen(&format!("#[event]\npub struct {name} {{")) {
            realizations.push(row(el, "anchor.event", format!("{cn}.{name}"), None));
        } else {
            gaps.push(json!({"element": el, "reason": "no #[event] found in the source"}));
        }
    }
    let _ = EventPlan::Legacy;
    for v in &g.plan.views {
        let f = v.ap.fn_name.trim_start_matches("r#");
        let el = id("view", &v.name);
        if seen(&format!(
            "pub fn {}<'info>(ctx: Context<'info, {}<'info>>",
            v.ap.fn_name,
            codegen::view_accounts_ty(v)
        )) {
            realizations.push(row(
                el,
                "anchor.view",
                format!("{cn}.{f}"),
                Some(format!("returns {} as return data", v.rust_ret())),
            ));
        } else {
            gaps.push(json!({"element": el, "reason": "no view instruction found in the source"}));
        }
    }
    for (name, iid) in &g.plan.interfaces {
        let el = id("interface", name);
        let hex = format!(
            "0x{:02x}, 0x{:02x}, 0x{:02x}, 0x{:02x}",
            iid[0], iid[1], iid[2], iid[3]
        );
        if seen(&format!("[{hex}]")) {
            realizations.push(row(
                el,
                "anchor.view",
                format!("{cn}.supports_interface"),
                Some(format!("interface_id == [{hex}] /* {name} */")),
            ));
        } else {
            gaps.push(json!({"element": el, "reason": "supports_interface does not report it"}));
        }
    }
    // Arcs (1.2): the account update each arc compiles to in its
    // transition's instruction, found by the comment the generator writes
    // before it; the k-th arc between the same place and transition is the
    // k-th such comment.
    let mut pairs: std::collections::BTreeMap<(String, String), usize> = Default::default();
    for arc in &schema.arcs {
        let pair = (arc.source.clone(), arc.target.clone());
        let k = pairs.entry(pair).or_insert(0);
        *k += 1;
        let local = if *k == 1 {
            format!("{}->{}", arc.source, arc.target)
        } else {
            format!("{}->{}~{k}", arc.source, arc.target)
        };
        let el = id("arc", &local);
        let input = schema.states.iter().any(|s| s.id == arc.source);
        let (place, action) = if input {
            (&arc.source, &arc.target)
        } else {
            (&arc.target, &arc.source)
        };
        let n = *k - 1;
        let state = g.plan.states.iter().find(|s| &s.id == place);
        let found = match (g.plan.actions.iter().find(|a| &a.id == action), state) {
            (Some(a), Some(st)) => {
                let lines = handler_lines(lib, &a.fn_name);
                let f = a.fn_name.trim_start_matches("r#");
                let token = schema
                    .states
                    .iter()
                    .any(|s| &s.id == place && s.kind == Kind::Token);
                let dir = if input { "input" } else { "output" };
                let text = if token {
                    let what = match (input, &arc.typ) {
                        (true, ArcType::Read) => "read arc from",
                        (true, ArcType::Inhibitor) => "inhibitor arc from",
                        _ => "",
                    };
                    let upd = format!("ctx.accounts.marking.{} = rt::", st.field);
                    let fold = if input { "rt::debit(" } else { "rt::credit(" };
                    if what.is_empty() {
                        // Tokens: the net change of the place, one line.
                        lines
                            .iter()
                            .find(|l| l.starts_with(&upd) && l.contains(fold))
                            .map(|l| l.to_string())
                    } else {
                        let head = format!("// {what} {place} (weight");
                        arc_text(&lines, &|l: &str| l.starts_with(&head), 0, &|l: &str| {
                            l.starts_with("require!(")
                        })
                    }
                } else if arc.batch {
                    let head = format!("// batch {dir} arc on {place}");
                    arc_text(&lines, &|l: &str| l == head, n, &|_| false)
                } else {
                    let head = format!("// {dir} arc {place}");
                    arc_text(
                        &lines,
                        &|l: &str| l == head || l.starts_with(&format!("{head}[")),
                        n,
                        &|l: &str| l.contains(" = ") && !l.starts_with("let "),
                    )
                };
                text.map(|t| (format!("{cn}.{f}"), t))
            }
            _ => None,
        };
        match found {
            Some((sym, text)) => realizations.push(row(el, "anchor.statement", sym, Some(text))),
            None => gaps.push(json!({"element": el, "reason": "no account update for this arc found in its instruction"})),
        }
    }
    // Roles (1.2): the id, as the bytes the program writes.
    for r in &schema.roles {
        let el = id("role", &r.name);
        match role_literal(&r.id).filter(|lit| seen(lit)) {
            Some(lit) => realizations.push(row(el, "anchor.constant", cn.to_string(), Some(lit))),
            None => gaps
                .push(json!({"element": el, "reason": "the program never writes this role's id"})),
        }
    }
    // Constraints: checked over the harness traces, not by the program.
    for c in &schema.constraints {
        gaps.push(json!({"element": id("constraint", &c.id), "reason": "an invariant over the marking: the harness checks it along each net's trace (src/trace.rs), the program does not"}));
    }
    extras.push(extra(
        net.clone(),
        "anchor.instruction",
        format!("{cn}.initialize"),
        "writes the genesis marking from the net's genesis parameters (the constructor)",
    ));
    extras.push(extra(
        net.clone(),
        "anchor.account",
        format!("{cn}.Marking"),
        "one PDA for every token and scalar place, with an event sequence and its bump",
    ));
    for e in &g.plan.errors {
        let base = crate::plan::BASE_ERRORS
            .iter()
            .any(|(n, _, _)| *n == e.name);
        let note = if base {
            "a firing-rule error every program carries"
        } else if e.kind == crate::plan::ErrorKind::Declared {
            "declared by the standard (OpenZeppelin), raised by no check"
        } else {
            continue;
        };
        extras.push(extra(
            net.clone(),
            "anchor.error",
            format!("{cn}.PflowError.{}", e.name),
            note,
        ));
    }

    // Element ids the standard has, of the kinds that count, must be covered.
    for el in standards::element_ids(net, schema) {
        let kind = el
            .split('#')
            .nth(1)
            .and_then(|k| k.split(':').next())
            .unwrap_or("");
        if !["place", "transition", "guard", "clause", "acl", "event"].contains(&kind) {
            continue;
        }
        let realized = realizations.iter().any(|r| r["element"] == json!(el));
        let gapped = gaps.iter().any(|r| r["element"] == json!(el));
        if !realized && !gapped {
            gaps.push(json!({"element": el, "reason": "the generator has no realization for this element"}));
        }
    }

    let mut vectors = Vec::new();
    for c in &g.cases {
        let t = schema
            .action_by_id(&c.transition)
            .map(|_| json!(id("transition", &c.transition)))
            .unwrap_or(Value::Null);
        let (result, contract) = if !c.encodable {
            (
                "not_a_contract_call",
                c.not_a_call.clone().unwrap_or_default(),
            )
        } else if c.agrees {
            ("agree", c.contract.clone())
        } else {
            ("known_disagreement", c.contract.clone())
        };
        let mut row = json!({
            "id": c.name,
            "suite": conformance::suite(),
            "transition": t,
            "expect": c.expect,
            "result": result,
            "contract": contract,
        });
        // (1.2, optional) the "not a call" class the vector was skipped for.
        if let Some(class) = &c.not_a_call {
            row["not_a_call"] = json!(class);
        }
        vectors.push(row);
    }

    let key = |v: &Value, ks: &[&str]| -> Vec<String> {
        ks.iter()
            .map(|k| v[*k].as_str().unwrap_or("").to_string())
            .collect()
    };
    realizations.sort_by_key(|v| key(v, &["element", "artifact_kind", "symbol"]));
    extras.sort_by_key(|v| key(v, &["attached_to", "artifact_kind", "symbol"]));
    gaps.sort_by_key(|v| key(v, &["element"]));
    vectors.sort_by_key(|v| key(v, &["id"]));
    Ok(json!({
        "net": net,
        "status": "generated",
        "reason": null,
        "file": file_of(g),
        "realizations": realizations,
        "extras": extras,
        "gaps": gaps,
        "vectors": vectors,
    }))
}

/// The realizations manifest over every generated canonical standard; a
/// standard the generator refused would be `refused` with its reason.
pub fn manifest(programs: &[&Generated]) -> Result<Value, String> {
    let mut nets = Vec::new();
    for s in standards::all() {
        match programs.iter().find(|g| g.plan.net_id == s.id) {
            Some(g) => nets.push(net_entry(g)?),
            None => nets.push(json!({
                "net": s.id,
                "status": "refused",
                "reason": "not generated in this run",
                "file": null,
                "realizations": [],
                "extras": [],
                "gaps": [],
                "vectors": [],
            })),
        }
    }
    nets.sort_by(|a, b| a["net"].as_str().cmp(&b["net"].as_str()));
    Ok(json!({
        "backend": "anchor",
        "format": "pflow-contract-manifest",
        "kind": "realizations",
        "nets": nets,
        "provenance": {
            "builder": codegen::GENERATOR,
            "build_target": "anchor",
            "source_repo": "pflow-xyz/pflow-solana",
            "source_path": "src",
            "checked_by": "make verify: anchor build of every program, then LiteSVM over its net's trace and every vector marked agree or known_disagreement, and the mutants",
        },
        "standards_sha256": standards_sha256(),
        "version": VERSION,
    }))
}
