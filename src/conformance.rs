//! pflow-cel's conformance vectors, held against the generated programs.
//!
//! pflow-rs's `crates/pflow-cel/testdata/conformance.json` is a list of
//! proposed firings: a net, an input marking, a transition, its bindings,
//! the output marking the proposal claims, and the verdict. The file is
//! vendored in `testdata/` and pinned by sha256 ([`VECTORS_SHA256`]).
//!
//! Each vector whose net a program was generated from becomes a *case* in
//! that program's `pflow/conformance.json`:
//!
//! - its bindings, *realized* the way the chain sees them
//!   ([`crate::trace::realize`]): a view the program computes from its own
//!   accounts, a signature the test can make, a receiver the test can
//!   deploy. A vector whose proposed value differs records it under
//!   `recomputed`;
//! - the program's *predicted* outcome: `pflow_tokenmodel::firing` over
//!   the realized call, down to the error variant (the first false clause);
//! - whether that prediction agrees with the vector's verdict.
//!
//! The LiteSVM test writes `marking_in` into the program's accounts, makes
//! the call and requires the program's outcome to be exactly the prediction
//! (the error, or acceptance and the predicted accounts). So every case
//! that agrees is a vector the program passes, and every case that does
//! not is a disagreement, listed with its reason in
//! `testdata/conformance-skips.json` and reported, never papered over.
//!
//! A vector whose `not_a_call` classes (conformance v4's shared
//! vocabulary) include one a transaction cannot express ([`NOT_A_CALL`]) is
//! never sent: it is `not_a_contract_call`, as pflow-solidity reports it,
//! neither an agreement nor a disagreement, and the manifest names the
//! class. Every other vector of a standard must be made as a call; a local
//! net's may also be skipped for this backend's own `unknown_transition` or
//! `untyped_argument`.
//!
//! A predicted refusal with a custom error also carries the line the
//! program logs before returning it ([`trace::expected_log`]): the error
//! with OpenZeppelin's arguments, or `PflowGuardFalse(<clause>)`.

use std::collections::{BTreeMap, BTreeSet};

use pflow_tokenmodel::firing::{self, Bindings, Marking, Native};
use pflow_tokenmodel::Schema;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::plan::{BindingSrc, ParamKind, Plan};
use crate::trace::{self, ZERO};
use crate::types::{parse_bytes32, StateTy, Ty};

/// The vectors, as committed in pflow-rs at the rev `Cargo.toml` pins.
pub const VECTORS: &str = include_str!("../testdata/conformance.json");

/// sha256 of [`VECTORS`]. A change to the file fails generation, `check`
/// and the tests until the new vectors are reviewed and this is updated.
pub const VECTORS_SHA256: &str = "6b276b4b42dba30fae6e6e90dd75993dd3f214cbb8acec53c393c327a7d52f8d";

/// Where the vectors come from, for messages.
pub const VECTORS_SOURCE: &str = "pflow-rs crates/pflow-cel/testdata/conformance.json";

/// The committed skip list.
pub const SKIPS: &str = include_str!("../testdata/conformance-skips.json");

/// The "not a call" classes (conformance v4's `not_a_call_classes`) a
/// Solana transaction cannot express: a zero caller (`Pubkey::default()`
/// has no key, so nothing signs as it), and the three pflow-solidity cannot
/// express either (`vectors::NOT_A_CALL`): an instruction carries every
/// argument, Borsh has no negative u64, and the accounts hold only
/// well-formed markings. `timestamp_range` (the Clock's `unix_timestamp`
/// is an i64) and `field_omitted` (an omitted field is written as zero, as
/// pflow-solidity does) are sent.
pub const NOT_A_CALL: &[&str] = &[
    "missing_binding",
    "zero_caller",
    "negative_uint",
    "malformed_marking",
];

/// The first of a vector's `not_a_call` classes this backend cannot express.
pub fn not_a_call_class(f: &Value) -> Option<String> {
    f["not_a_call"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|c| NOT_A_CALL.contains(c))
        .map(str::to_string)
}

/// The caller of a vector that binds none.
pub const DEFAULT_CALLER: &str = "0x000000000000000000000000000000000000c0de";

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The vectors, after checking the pin.
pub fn vectors() -> Result<Value, String> {
    let got = sha256_hex(VECTORS.as_bytes());
    if got != VECTORS_SHA256 {
        return Err(format!(
            "testdata/conformance.json has sha256 {got}, pinned {VECTORS_SHA256}: \
             the vectors changed; review them against {VECTORS_SOURCE} and update the pin"
        ));
    }
    serde_json::from_str(VECTORS).map_err(|e| format!("testdata/conformance.json: {e}"))
}

/// The sections of the vectors that belong to one net.
const NET_SECTIONS: [&str; 5] = [
    "guards",
    "initial_markings",
    "firings",
    "invariants",
    "traces",
];

/// One net's slice of the vectors, byte for byte as pflow-rs's
/// `conformance_split` cuts it (and `bazel/tools/conformance_split.rs`
/// here, which calls this): the file's `version`, that net under `nets`,
/// and the guards, initial markings, firings, invariants and traces whose
/// `net` it is, in file order, and the net's `trace_bounds`; pretty-printed with sorted keys and a final newline. A program's
/// `pflow/conformance.json` names its slices' sha256s, not the whole
/// file's, so a change to one net's vectors changes one program's file
/// (Bazel's per-standard targets, docs/bazel.md).
pub fn slice(vectors: &Value, net: &str) -> Result<String, String> {
    let nets = vectors["nets"].as_object().ok_or("no \"nets\" object")?;
    let entry = nets
        .get(net)
        .ok_or_else(|| format!("no net {net} in the vectors"))?;
    let mut s = Map::new();
    s.insert("version".into(), vectors["version"].clone());
    s.insert("nets".into(), json!({ net: entry }));
    for section in NET_SECTIONS {
        let entries: Vec<Value> = vectors[section]
            .as_array()
            .ok_or_else(|| format!("no {section:?} array"))?
            .iter()
            .filter(|e| e["net"].as_str() == Some(net))
            .cloned()
            .collect();
        s.insert(section.into(), Value::Array(entries));
    }
    // The bounds of the trace exploration: the shared domains, and this
    // net's graphs and refuted invariants (nothing global, so one net's
    // edit moves one slice).
    if let Some(tb) = vectors.get("trace_bounds").filter(|v| v.is_object()) {
        let of_net = |key: &str| -> Value {
            Value::Array(
                tb[key]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter(|e| e["net"].as_str() == Some(net))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
            )
        };
        s.insert(
            "trace_bounds".into(),
            json!({
                "integer": tb["integer"], "tiers": tb["tiers"],
                "graphs": of_net("graphs"), "invariants_refuted": of_net("invariants_refuted"),
            }),
        );
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(s)).map_err(|e| e.to_string())?;
    text.push('\n');
    Ok(text)
}

/// The suite, as a realization manifest names it.
pub fn suite() -> String {
    let v = vectors().ok();
    let version = v.as_ref().and_then(|v| v["version"].as_u64()).unwrap_or(1);
    format!("pflow-cel/conformance.json@{version}")
}

/// Why a vector is not held to a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// The generator refuses the net (a type or state with no Solana mapping).
    NetRefused,
    /// The generator refuses the net because of a guard it cannot translate.
    GuardUntranslatable,
    /// The program runs the vector and reaches a different verdict. A
    /// finding, kept visible until one side changes.
    Disagreement,
}

impl Category {
    fn parse(s: &str) -> Result<Category, String> {
        match s {
            "net_refused" => Ok(Category::NetRefused),
            "guard_untranslatable" => Ok(Category::GuardUntranslatable),
            "disagreement" => Ok(Category::Disagreement),
            other => Err(format!("unknown skip category {other:?}")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Category::NetRefused => "net_refused",
            Category::GuardUntranslatable => "guard_untranslatable",
            Category::Disagreement => "disagreement",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Skip {
    pub vector: String,
    pub net: String,
    pub category: Category,
    pub reason: String,
    /// For a refused net: text the generator's refusal must contain.
    pub refusal: Option<String>,
}

/// The skip list, after checking it was written against the pinned vectors.
pub fn skips() -> Result<Vec<Skip>, String> {
    let v: Value =
        serde_json::from_str(SKIPS).map_err(|e| format!("testdata/conformance-skips.json: {e}"))?;
    if v["vectors_sha256"].as_str() != Some(VECTORS_SHA256) {
        return Err(format!(
            "testdata/conformance-skips.json was written for vectors {}, not the pinned {VECTORS_SHA256}",
            v["vectors_sha256"]
        ));
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for s in v["skips"].as_array().ok_or("skips: not a list")? {
        let field = |k: &str| -> Result<String, String> {
            s[k].as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("skip {s}: no {k}"))
        };
        let skip = Skip {
            vector: field("vector")?,
            net: field("net")?,
            category: Category::parse(&field("category")?)?,
            reason: field("reason")?,
            refusal: s["refusal"].as_str().map(str::to_string),
        };
        if skip.category != Category::Disagreement && skip.refusal.is_none() {
            return Err(format!(
                "skip {}: a refused net needs the refusal text",
                skip.vector
            ));
        }
        if !seen.insert(skip.vector.clone()) {
            return Err(format!("skip {}: listed twice", skip.vector));
        }
        out.push(skip);
    }
    Ok(out)
}

/// A net's schema as the vectors carry it, with the net's capacities (a
/// version-1 suite gives them beside the schema) on its places.
pub fn net_schema(vectors: &Value, net: &str) -> Result<Schema, String> {
    let n = vectors["nets"]
        .get(net)
        .ok_or_else(|| format!("the vectors have no net {net}"))?;
    let mut s: Schema =
        serde_json::from_value(n["schema"].clone()).map_err(|e| format!("net {net}: {e}"))?;
    if let Some(cap) = n.get("capacity").and_then(Value::as_object) {
        for st in &mut s.states {
            if let Some(c) = cap.get(&st.id).and_then(Value::as_i64) {
                st.capacity = c;
            }
        }
    }
    Ok(s)
}

/// Whether two schemas are the same net, names aside.
pub fn same_net(a: &Schema, b: &Schema) -> bool {
    let mut a = serde_json::to_value(a).unwrap();
    let mut b = serde_json::to_value(b).unwrap();
    a["name"] = Value::Null;
    b["name"] = Value::Null;
    a == b
}

/// The vectors' nets that are this program's net: by id for a canonical
/// standard, by content for a local net.
pub fn nets_of(vectors: &Value, net_id: &str, schema: &Schema) -> Vec<String> {
    let Some(nets) = vectors["nets"].as_object() else {
        return Vec::new();
    };
    if net_id.starts_with("pflow/") {
        return nets.keys().filter(|n| *n == net_id).cloned().collect();
    }
    nets.keys()
        .filter(|n| net_schema(vectors, n).is_ok_and(|s| same_net(&s, schema)))
        .cloned()
        .collect()
}

/// The schema a program's vectors are fired over: the standard instantiated
/// with the walk's genesis arguments (as the vectors are), normalized.
pub fn program_schema(schema: &Schema) -> Result<Schema, String> {
    let s = crate::plan::normalize(schema);
    s.instantiate(&trace::genesis_args(&s))
}

/// Why a JSON value is not a `t` the program can take.
fn check_arg(plan: &Plan, t: Ty, v: &Value) -> Result<(), String> {
    let int_ok = |v: &Value| v.as_i64().is_some_and(|n| n >= 0);
    match t {
        Ty::U64 => int_ok(v)
            .then_some(())
            .ok_or_else(|| format!("{v} is not a u64 within int64")),
        Ty::Pubkey => v
            .as_str()
            .map(|_| ())
            .ok_or_else(|| format!("{v} is not an address")),
        Ty::Bool => v
            .as_bool()
            .map(|_| ())
            .ok_or_else(|| format!("{v} is not a bool")),
        Ty::Bytes32 => v
            .as_str()
            .and_then(parse_bytes32)
            .map(|_| ())
            .ok_or_else(|| format!("{v} is not a bytes32")),
        Ty::VecU64 => match v.as_array() {
            Some(a) if a.iter().all(int_ok) => Ok(()),
            _ => Err(format!("{v} is not an array of u64")),
        },
        Ty::Struct(si) => {
            let o = v
                .as_object()
                .ok_or_else(|| format!("{v} is not a struct"))?;
            for (k, e) in o {
                let f = plan.structs[si]
                    .fields
                    .iter()
                    .find(|f| &f.name == k)
                    .ok_or_else(|| format!("{k} is not a field of {}", plan.structs[si].name))?;
                check_arg(plan, f.ty, e)?;
            }
            Ok(())
        }
        Ty::Bytes => Ok(()),
        Ty::Str => v
            .as_str()
            .map(|_| ())
            .ok_or_else(|| format!("{v} is not a string")),
    }
}

/// Why a canonical marking cannot be written into the program's accounts.
fn check_marking(plan: &Plan, m: &Marking) -> Result<(), String> {
    fn leaves(v: &Value, depth: usize, out: &mut Vec<Value>) {
        if depth == 0 {
            out.push(v.clone());
        } else if let Value::Object(o) = v {
            for e in o.values() {
                leaves(e, depth - 1, out);
            }
        }
    }
    for st in &plan.states {
        let Some(v) = m.get(&st.id) else { continue };
        let (depth, t) = match &st.ty {
            StateTy::Token => (0, Ty::U64),
            StateTy::Scalar(t) => (0, *t),
            StateTy::Map { keys, value } => (keys.len(), *value),
        };
        let mut ls = Vec::new();
        leaves(v, depth, &mut ls);
        for l in ls {
            check_arg(plan, t, &l).map_err(|e| format!("{}: {e}", st.id))?;
        }
    }
    Ok(())
}

/// A vector as a call: the canonical input marking and the completed
/// bindings, or why it cannot be made.
fn as_call(plan: &Plan, schema: &Schema, f: &Value) -> Result<(Marking, Bindings), String> {
    let t = f["transition"].as_str().unwrap_or("");
    let ap = plan
        .actions
        .iter()
        .find(|a| a.id == t)
        .ok_or_else(|| format!("no instruction {t}"))?;
    let m: Marking = serde_json::from_value(f["marking_in"].clone())
        .map_err(|e| format!("{MARKING_PREFIX}: {e}"))?;
    firing::check_marking(schema, &m, "in").map_err(|v| format!("{MARKING_PREFIX}: {v}"))?;
    let mc = firing::canonical(schema, &m);
    check_marking(plan, &mc).map_err(|e| format!("{MARKING_PREFIX}: {e}"))?;
    let b: Bindings =
        serde_json::from_value(f["bindings"].clone()).map_err(|e| format!("bindings: {e}"))?;
    for name in b.keys() {
        if name == "caller" {
            continue;
        }
        let known = ap
            .params
            .iter()
            .any(|p| &p.name == name && p.kind == ParamKind::Net)
            || ap.bindings.iter().any(|x| &x.name == name);
        if !known {
            return Err(format!("{t} takes no argument {name}"));
        }
    }
    let mut out = Bindings::new();
    let caller = b.get("caller").cloned().unwrap_or(json!(DEFAULT_CALLER));
    if caller.as_str().is_none_or(|c| c == ZERO) {
        return Err(format!("the caller {caller} cannot sign"));
    }
    out.insert("caller".into(), caller);
    for p in &ap.params {
        if p.kind != ParamKind::Net {
            continue;
        }
        let v = b
            .get(&p.name)
            .ok_or_else(|| format!("argument {} is missing", p.name))?;
        check_arg(plan, p.ty, v).map_err(|e| format!("argument {}: {e}", p.name))?;
        out.insert(p.name.clone(), v.clone());
    }
    for x in &ap.bindings {
        let v = b.get(&x.name).ok_or_else(|| {
            format!(
                "declared binding {} is missing (the program computes it)",
                x.name
            )
        })?;
        check_arg(plan, x.ty, v).map_err(|e| format!("binding {}: {e}", x.name))?;
        out.insert(x.name.clone(), v.clone());
    }
    Ok((mc, out))
}

/// This backend's own "not a call" classes, for a local net's vector the
/// shared vocabulary does not cover: `unknown_transition` (no instruction
/// has its name) and `untyped_argument` (an argument the instruction does
/// not take, or one its type cannot carry, such as a fractional amount).
fn own_class(why: &str) -> Option<String> {
    if why.starts_with("no instruction") {
        Some("unknown_transition".into())
    } else if why.contains("takes no argument") || why.contains(" is not a") {
        Some("untyped_argument".into())
    } else {
        None
    }
}

/// How a `why` that is about `marking_in` starts.
const MARKING_PREFIX: &str = "marking_in";

/// The violation kind an outcome of the program means.
fn verdict_of(plan: &Plan, result: &str) -> &'static str {
    if result == "ok" {
        return "valid";
    }
    match plan.error_kind(result) {
        Some(k) => k.as_str(),
        None => "unknown",
    }
}

/// One case and its summary.
pub struct Case {
    pub name: String,
    pub transition: String,
    pub expect: String,
    /// The program's verdict (`valid` or the violation kind), for a call.
    pub contract: String,
    pub encodable: bool,
    /// For a vector that is not a call: the class it was skipped for.
    pub not_a_call: Option<String>,
    pub agrees: bool,
    pub why: String,
}

fn expect_str(e: &Value) -> String {
    if e["valid"].as_bool() == Some(true) {
        "valid".into()
    } else {
        e["violation"].as_str().unwrap_or("invalid").to_string()
    }
}

/// The program's cases for the vectors of its net, as `conformance.json`;
/// `None` when the vectors have no firing of it.
pub fn cases(plan: &Plan, schema: &Schema) -> Result<Option<(String, Vec<Case>)>, String> {
    let v = vectors()?;
    let nets = nets_of(&v, &plan.net_id, schema);
    if nets.is_empty() {
        return Ok(None);
    }
    let mine = program_schema(schema)?;
    for n in &nets {
        let theirs = crate::plan::normalize(&net_schema(&v, n)?);
        if !same_net(&theirs, &mine) {
            return Err(format!(
                "the vectors' net {n} is not this generator's {}: pflow-rs and the vectors are out of step",
                plan.net_id
            ));
        }
    }
    let skips = skips()?;
    let mut out = Vec::new();
    let mut summary = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    for f in v["firings"].as_array().ok_or("firings: not a list")? {
        let net = f["net"].as_str().unwrap_or("");
        if !nets.iter().any(|n| n == net) {
            continue;
        }
        let name = f["name"].as_str().unwrap_or("").to_string();
        let t = f["transition"].as_str().unwrap_or("").to_string();
        let expect = expect_str(&f["expect"]);
        let mut case = Map::new();
        case.insert("name".into(), json!(name));
        case.insert("net".into(), json!(net));
        case.insert("transition".into(), json!(t));
        case.insert("expect".into(), f["expect"].clone());
        let mut contract = String::new();
        // A vector whose `not_a_call` classes include one a transaction
        // cannot express is no call (pflow-solidity's
        // `not_a_contract_call`): neither agreement nor disagreement. Every
        // other vector must be made as a call.
        let mut class = not_a_call_class(f);
        let call = match &class {
            Some(c) => Err(format!("not a call: {c}")),
            None => as_call(plan, &mine, f).inspect_err(|why| {
                // The shared vocabulary covers the standards' vectors; a
                // local net's may also name a transition the program does
                // not have, or an argument its types cannot carry.
                class = own_class(why).filter(|_| !net.starts_with("pflow/"));
                if class.is_none() {
                    problems.push(format!(
                        "vector {name} ({net}) carries no not_a_call class this backend skips, but it cannot be made as a call: {why}"
                    ));
                }
            }),
        };
        let (encodable, agrees, why) = match call {
            Err(why) => {
                case.insert("encodable".into(), json!(false));
                case.insert("not_a_call".into(), json!(class));
                case.insert("why".into(), json!(why));
                (false, true, why)
            }
            Ok((m, b)) => {
                let ap = plan.actions.iter().find(|a| a.id == t).unwrap();
                let r = trace::realize(plan, ap, &m, &b, 0);
                let caps = BTreeMap::new();
                let out = firing::propose(&mine, &caps, &m, &t, &r.bindings, &Native);
                let (result, marking, event, emitted, log) = match &out {
                    Ok(next) => (
                        "ok".to_string(),
                        json!(next),
                        trace::expected_event(plan, &mine, ap, &m, &r.bindings, 1)?,
                        trace::expected_emits(&mine, ap, &m, &r.bindings)?,
                        Value::Null,
                    ),
                    Err(viol) => (
                        trace::expected_error(plan, &mine, ap, &m, &r.bindings, viol)
                            .map_err(|e| format!("vector {name}: {e}"))?,
                        Value::Null,
                        Value::Null,
                        json!([]),
                        trace::expected_log(&mine, ap, &m, &r.bindings, viol)
                            .map_err(|e| format!("vector {name}: {e}"))?,
                    ),
                };
                let got = verdict_of(plan, &result);
                contract = got.to_string();
                // A refusal the standard names a custom error for must fail
                // with that error (an Anchor error code per OZ error name).
                let want_error = f["expect"]["error"].as_str().unwrap_or("");
                let error_ok = want_error.is_empty() || result == want_error;
                let agrees = error_ok
                    && match expect.as_str() {
                        "valid" => {
                            got == "valid" && {
                                let want: Marking =
                                    serde_json::from_value(f["marking_out"].clone())
                                        .map_err(|e| format!("vector {name}: {e}"))?;
                                json!(firing::canonical(&mine, &want)) == marking
                            }
                        }
                        // A claimed output that is not even a marking of the net
                        // (the input was checked above): the program's own output
                        // is a marking of the net, so it differs.
                        "malformed_marking" => got == "valid",
                        "marking_mismatch" => {
                            got == "valid" && {
                                let want: Marking =
                                    serde_json::from_value(f["marking_out"].clone())
                                        .unwrap_or_default();
                                json!(firing::canonical(&mine, &want)) != marking
                            }
                        }
                        k => got == k,
                    };
                let why = if agrees {
                    String::new()
                } else {
                    let rc: Vec<String> = r
                        .recomputed
                        .iter()
                        .map(|(k, (a, b))| format!("{k}: vector {a}, chain {b}"))
                        .collect();
                    let mut w =
                        format!("the program would end {result} ({got}), the vector says {expect}");
                    if !error_ok {
                        w.push_str(&format!(" with {want_error}"));
                    }
                    if !rc.is_empty() {
                        w.push_str(&format!(
                            " [recomputed {}; clock {}]",
                            rc.join("; "),
                            r.clock
                        ));
                    }
                    w
                };
                case.insert("encodable".into(), json!(true));
                case.insert("clock".into(), json!(r.clock));
                case.insert("bindings".into(), json!(r.bindings));
                case.insert("marking_in".into(), json!(m));
                case.insert(
                    "recomputed".into(),
                    json!(r
                        .recomputed
                        .iter()
                        .map(|(k, (a, b))| (k.clone(), json!({"vector": a, "chain": b})))
                        .collect::<Map<_, _>>()),
                );
                case.insert(
                    "predicted".into(),
                    json!({"result": result, "marking": marking, "event": event, "emitted": emitted, "log": log}),
                );
                (true, agrees, why)
            }
        };
        let listed = skips
            .iter()
            .find(|s| s.vector == name && s.category == Category::Disagreement);
        match (agrees, listed) {
            (false, None) => {
                problems.push(format!("vector {name} ({net}) disagrees, unlisted: {why}"))
            }
            (true, Some(_)) => problems.push(format!(
                "vector {name} ({net}) is listed as a disagreement, but the program agrees: \
                 take it out of testdata/conformance-skips.json"
            )),
            _ => {}
        }
        case.insert("agrees".into(), json!(agrees));
        case.insert(
            "disagreement".into(),
            listed.map(|s| json!(s.reason)).unwrap_or(Value::Null),
        );
        summary.push(Case {
            name: name.clone(),
            transition: t,
            expect,
            contract,
            encodable,
            not_a_call: class,
            agrees,
            why,
        });
        out.push(Value::Object(case));
    }
    if !problems.is_empty() {
        return Err(format!(
            "{}\nA disagreement is a finding: list each in testdata/conformance-skips.json with its reason",
            problems.join("\n")
        ));
    }
    let mut slices = Map::new();
    for n in &nets {
        slices.insert(n.clone(), json!(sha256_hex(slice(&v, n)?.as_bytes())));
    }
    let doc = json!({
        "suite": suite(),
        "slices_sha256": slices,
        "cases": out,
    });
    let mut s = serde_json::to_string_pretty(&doc).unwrap();
    s.push('\n');
    Ok(Some((s, summary)))
}

/// Which program runs each vector, and which vectors are skipped and why.
#[derive(Debug, Default)]
pub struct Audit {
    /// program -> vectors it runs (sent as calls)
    pub run: BTreeMap<String, Vec<String>>,
    /// program -> vectors that cannot be made as calls (they agree iff invalid)
    pub not_encodable: BTreeMap<String, Vec<String>>,
    /// (category, reason) -> vectors skipped for it
    pub skipped: BTreeMap<(String, String), Vec<String>>,
    /// vectors run whose verdict differs from the vector's (listed)
    pub disagreements: Vec<String>,
}

/// Accounts for every vector: run by a program, or skipped with a reason
/// the generator still stands by (each refused net is still refused).
pub fn audit(programs: &[(&Plan, &Schema)]) -> Result<Audit, String> {
    let v = vectors()?;
    let skips = skips()?;
    let mut a = Audit::default();
    let mut covered: BTreeSet<String> = BTreeSet::new();
    for (plan, schema) in programs {
        let Some((_, cases)) = cases(plan, schema)? else {
            continue;
        };
        for c in cases {
            covered.insert(c.name.clone());
            if !c.agrees {
                a.disagreements.push(c.name.clone());
            }
            if c.encodable {
                a.run
                    .entry(plan.crate_name.clone())
                    .or_default()
                    .push(c.name);
            } else {
                a.not_encodable
                    .entry(plan.crate_name.clone())
                    .or_default()
                    .push(c.name);
            }
        }
    }
    let mut problems = Vec::new();
    for f in v["firings"].as_array().ok_or("firings: not a list")? {
        let name = f["name"].as_str().unwrap_or("").to_string();
        let net = f["net"].as_str().unwrap_or("");
        if covered.contains(&name) {
            continue;
        }
        match skips.iter().find(|s| s.vector == name) {
            None => {
                let why = match net_schema(&v, net).and_then(|sch| Plan::from_schema(&sch)) {
                    Ok(_) => "the net generates, but no program is generated from it".to_string(),
                    Err(e) => format!("the generator refuses the net: {e}"),
                };
                problems.push(format!(
                    "vector {name} ({net}) is neither run by a program nor listed as skipped ({why})"
                ))
            }
            Some(s) if s.category == Category::Disagreement => problems.push(format!(
                "vector {name} is listed as a disagreement but no program runs it"
            )),
            Some(s) => {
                let refusal = s.refusal.clone().unwrap_or_default();
                match net_schema(&v, net).and_then(|sch| Plan::from_schema(&sch)) {
                    Ok(_) => problems.push(format!(
                        "vector {name}: net {net} is listed as refused, but it generates now"
                    )),
                    Err(e) if !e.contains(&refusal) => problems.push(format!(
                        "vector {name}: net {net} is refused with {e:?}, not {refusal:?}"
                    )),
                    Err(_) => a
                        .skipped
                        .entry((s.category.as_str().to_string(), s.reason.clone()))
                        .or_default()
                        .push(name),
                }
            }
        }
    }
    if problems.is_empty() {
        Ok(a)
    } else {
        Err(problems.join("\n"))
    }
}

// ---------------------------------------------------------------------
// Conformance v6: the traces
// ---------------------------------------------------------------------

/// What a program's traces came to, for reports and the README.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TraceTally {
    pub traces: usize,
    pub steps: usize,
    /// Steps the net accepts (every one must be a call).
    pub valid: usize,
    /// Steps the net refuses and the chain is sent.
    pub refused: usize,
    /// Refused steps the chain cannot express (`zero_caller`): never sent.
    pub not_a_call: usize,
    /// Steps whose realized call comes to something other than the
    /// trace's step (listed in `testdata/conformance-skips.json`).
    pub disagreements: usize,
    /// Valid steps the chain cannot take as the trace has them (the receiver
    /// is the caller): not sent, the net's marking written into the accounts.
    pub resynced: usize,
    pub invariants: usize,
}

/// `sum(weight * total(place))` of an invariant row of the file over `m`.
fn invariant_value(inv: &Value, m: &Marking) -> i128 {
    inv["terms"]
        .as_array()
        .map(|ts| {
            ts.iter()
                .map(|t| {
                    let place = t["place"].as_str().unwrap_or("");
                    let w = t["weight"].as_i64().unwrap_or(0) as i128;
                    let count = t["agg"].as_str() == Some("count");
                    w * pflow_tokenmodel::invariants::total(m, place, count)
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Header pretty, one line per step, as `trace.json` is written.
fn traces_text(head: &Value, traces: &[Value]) -> String {
    let mut head = head.clone();
    head.as_object_mut().unwrap().remove("traces");
    let mut s = serde_json::to_string_pretty(&head).unwrap();
    s.truncate(s.len() - 2);
    s.push_str(",\n  \"traces\": [\n");
    let mut parts = Vec::new();
    for t in traces {
        let mut h = t.clone();
        let steps = h
            .as_object_mut()
            .unwrap()
            .remove("steps")
            .unwrap_or(Value::Null);
        let mut hs = serde_json::to_string(&h).unwrap();
        hs.truncate(hs.len() - 1);
        let lines: Vec<String> = steps
            .as_array()
            .unwrap()
            .iter()
            .map(|x| format!("      {}", serde_json::to_string(x).unwrap()))
            .collect();
        parts.push(format!(
            "    {hs},\"steps\":[\n{}\n    ]}}",
            lines.join(",\n")
        ));
    }
    s.push_str(&parts.join(",\n"));
    s.push_str("\n  ]\n}\n");
    s
}

/// The program's traces: each of the vectors' conformance v6 traces for its
/// net, from genesis, every step *realized* the way the chain sees it
/// ([`trace::realize`]) and *predicted* by `pflow_tokenmodel::firing` over
/// the realized call, with the marking carried from step to step. The file
/// is `pflow/traces.json`; the harness replays it on one deployment per
/// trace (`pflow_harness::run_traces`).
///
/// A valid step must be a call, and its prediction must be the trace's
/// (the marking after it): a step that is not is a disagreement and has to
/// be listed in `testdata/conformance-skips.json` as
/// `<trace name>#<step>`. A refused step may be no call
/// ([`NOT_A_CALL`]): it changes nothing and is not sent.
pub fn traces(plan: &Plan, schema: &Schema) -> Result<Option<(String, TraceTally)>, String> {
    let v = vectors()?;
    let nets = nets_of(&v, &plan.net_id, schema);
    if nets.is_empty() {
        return Ok(None);
    }
    let mine = program_schema(schema)?;
    let skips = skips()?;
    let caps = BTreeMap::new();
    let genesis = firing::canonical(
        &mine,
        &pflow_tokenmodel::Runtime::new(mine.clone()).marking_json(),
    );
    let invs: Vec<Value> = v["invariants"]
        .as_array()
        .ok_or("invariants: not a list")?
        .iter()
        .filter(|i| {
            i["net"]
                .as_str()
                .is_some_and(|n| nets.iter().any(|m| m == n))
        })
        .cloned()
        .collect();
    if !v["traces"].as_array().into_iter().flatten().any(|t| {
        t["net"]
            .as_str()
            .is_some_and(|n| nets.iter().any(|m| m == n))
    }) {
        return Ok(None);
    }
    let mut problems: Vec<String> = Vec::new();
    let mut tally = TraceTally {
        invariants: invs.len(),
        ..TraceTally::default()
    };
    let mut seen_disagreements: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for t in v["traces"].as_array().ok_or("traces: not a list")? {
        let net = t["net"].as_str().unwrap_or("");
        if !nets.iter().any(|n| n == net) {
            continue;
        }
        let tname = t["name"].as_str().unwrap_or("").to_string();
        let initial: Marking = serde_json::from_value(t["initial"].clone())
            .map_err(|e| format!("trace {tname}: initial: {e}"))?;
        let initial = firing::canonical(&mine, &initial);
        if initial != genesis {
            problems.push(format!(
                "trace {tname}: its initial marking is not the genesis marking `initialize` writes \
                 (the walk's genesis arguments): {} vs {}",
                json!(initial),
                json!(genesis)
            ));
        }
        for inv in &invs {
            let got = invariant_value(inv, &initial);
            if got != inv["total"].as_i64().unwrap_or(0) as i128 {
                problems.push(format!(
                    "trace {tname}: invariant {} fails at genesis ({got})",
                    inv["id"]
                ));
            }
        }
        let mut m = initial.clone();
        let mut clock: i64 = 1;
        let mut seq: u64 = 0;
        let mut steps = Vec::new();
        tally.traces += 1;
        for (i, s) in t["steps"]
            .as_array()
            .ok_or("steps: not a list")?
            .iter()
            .enumerate()
        {
            let name = format!("{tname}#{i}");
            let tr = s["transition"].as_str().unwrap_or("").to_string();
            let valid = s["expect"]["valid"].as_bool() == Some(true);
            tally.steps += 1;
            let mut step = Map::new();
            step.insert("transition".into(), json!(tr));
            step.insert("expect".into(), s["expect"].clone());
            let mut class = not_a_call_class(s);
            let probe = json!({"transition": tr, "marking_in": m, "bindings": s["bindings"]});
            let call = match &class {
                Some(c) => Err(format!("not a call: {c}")),
                None => as_call(plan, &mine, &probe).inspect_err(|why| {
                    class = own_class(why).filter(|_| !net.starts_with("pflow/"));
                }),
            };
            match call {
                Err(why) => {
                    if valid || class.is_none() {
                        problems.push(format!(
                            "trace step {name} ({net}) cannot be made as a call and carries no \
                             not_a_call class this backend skips (a valid step must be a call): {why}"
                        ));
                    }
                    tally.not_a_call += 1;
                    step.insert("encodable".into(), json!(false));
                    step.insert("not_a_call".into(), json!(class));
                    step.insert("why".into(), json!(why));
                }
                Ok((mc, b)) => {
                    let ap = plan.actions.iter().find(|a| a.id == tr).unwrap();
                    let r = trace::realize(plan, ap, &mc, &b, clock);
                    clock = r.clock;
                    let res = firing::propose(&mine, &caps, &mc, &tr, &r.bindings, &Native);
                    // A callback receiver that is the caller is an account that
                    // signs, so no program: it answers the hook as an account
                    // does (`eoa_accepts`), whatever the trace's answer says.
                    // A step the trace takes or refuses on that answer is then
                    // no call the chain can make as it stands, and is listed,
                    // never hidden. A refused one changes nothing: it is not
                    // sent. A valid one has to move the state, so the harness
                    // writes the net's marking after it into the accounts
                    // (`resync`) and goes on from there.
                    let flipped: Vec<&str> = ap
                        .bindings
                        .iter()
                        .filter(|bp| {
                            matches!(&bp.source, BindingSrc::Callback(c)
                                if r.recomputed.contains_key(&bp.name)
                                    && b.get(&ap.params[c.receiver].name) == b.get("caller"))
                        })
                        .map(|bp| bp.name.as_str())
                        .collect();
                    if valid != res.is_ok() && !flipped.is_empty() {
                        let why = format!(
                            "the receiver is the caller, which signs and so is no program: it answers the hook as an account does ({}: trace {}, chain {}), \
                             so the program would {} a step the net {}",
                            flipped[0],
                            r.recomputed[flipped[0]].0,
                            r.recomputed[flipped[0]].1,
                            if valid { "refuse" } else { "accept" },
                            if valid { "accepts" } else { "refuses" },
                        );
                        let listed = skips
                            .iter()
                            .find(|x| x.vector == name && x.category == Category::Disagreement);
                        if listed.is_none() {
                            problems.push(format!(
                                "trace step {name} ({net}) is no call, unlisted: {why}"
                            ));
                        }
                        seen_disagreements.insert(name.clone());
                        step.insert("encodable".into(), json!(false));
                        step.insert("not_a_call".into(), json!("callback_receiver_is_caller"));
                        step.insert("why".into(), json!(why));
                        step.insert(
                            "disagreement".into(),
                            listed.map(|x| json!(x.reason)).unwrap_or(Value::Null),
                        );
                        if valid {
                            let want: Marking = serde_json::from_value(s["marking"].clone())
                                .map_err(|e| format!("trace step {name}: marking: {e}"))?;
                            let next = firing::canonical(&mine, &want);
                            let mut changes: Map<String, Value> = next
                                .iter()
                                .filter(|(k, x)| mc.get(*k) != Some(*x))
                                .map(|(k, x)| (k.clone(), (*x).clone()))
                                .collect();
                            for k in mc.keys() {
                                if !next.contains_key(k) {
                                    changes.insert(k.clone(), Value::Null);
                                }
                            }
                            step.insert("resync".into(), json!(true));
                            step.insert(
                                "predicted".into(),
                                json!({"result": "ok", "changes": changes}),
                            );
                            for inv in &invs {
                                let got = invariant_value(inv, &next);
                                if got != inv["total"].as_i64().unwrap_or(0) as i128 {
                                    problems.push(format!("trace step {name}: invariant {} fails after the step ({got})", inv["id"]));
                                }
                            }
                            m = next;
                            tally.valid += 1;
                            tally.resynced += 1;
                        } else {
                            tally.not_a_call += 1;
                        }
                        steps.push(Value::Object(step));
                        continue;
                    }
                    let want_error = s["expect"]["error"].as_str().unwrap_or("");
                    let want_at = s["expect"]["at"].as_str().unwrap_or("");
                    let recomputed_text = r
                        .recomputed
                        .iter()
                        .map(|(k, (a, b))| format!("{k}: trace {a}, chain {b}"))
                        .collect::<Vec<_>>()
                        .join("; ");
                    let (agrees, why, predicted) = match &res {
                        Ok(next) => {
                            seq += 1;
                            let ev = trace::expected_event(plan, &mine, ap, &mc, &r.bindings, seq)?;
                            let emitted = trace::expected_emits(&mine, ap, &mc, &r.bindings)?;
                            let agrees = valid && {
                                let want: Marking = serde_json::from_value(s["marking"].clone())
                                    .map_err(|e| format!("trace step {name}: marking: {e}"))?;
                                firing::canonical(&mine, &want) == *next
                            };
                            let why = if agrees {
                                String::new()
                            } else if valid {
                                "the program ends in a marking other than the trace's".to_string()
                            } else {
                                format!("the program would accept this step, the trace refuses it ({}) [recomputed {recomputed_text}]", expect_str(&s["expect"]))
                            };
                            let changes: Map<String, Value> = next
                                .iter()
                                .filter(|(k, x)| mc.get(*k) != Some(*x))
                                .map(|(k, x)| (k.clone(), (*x).clone()))
                                .collect();
                            // Places the step emptied are not in `next`.
                            let mut changes = changes;
                            for k in mc.keys() {
                                if !next.contains_key(k) {
                                    changes.insert(k.clone(), Value::Null);
                                }
                            }
                            let p = json!({"result": "ok", "changes": changes, "event": ev, "emitted": emitted, "log": Value::Null});
                            // The marking the next step starts from.
                            let after = next.clone();
                            for inv in &invs {
                                let got = invariant_value(inv, &after);
                                if got != inv["total"].as_i64().unwrap_or(0) as i128 {
                                    problems.push(format!("trace step {name}: invariant {} fails after the step ({got})", inv["id"]));
                                }
                            }
                            m = after;
                            tally.valid += 1;
                            (agrees, why, p)
                        }
                        Err(viol) => {
                            let result =
                                trace::expected_error(plan, &mine, ap, &mc, &r.bindings, viol)
                                    .map_err(|e| format!("trace step {name}: {e}"))?;
                            let log = trace::expected_log(&mine, ap, &mc, &r.bindings, viol)
                                .map_err(|e| format!("trace step {name}: {e}"))?;
                            let got = verdict_of(plan, &result);
                            let error_ok = want_error.is_empty() || result == want_error;
                            let at_ok = want_at.is_empty() || viol.at == want_at;
                            let agrees =
                                !valid && error_ok && at_ok && got == expect_str(&s["expect"]);
                            let why = if agrees {
                                String::new()
                            } else {
                                format!(
                                    "the program would end {result} ({got}) at {}, the trace says {} at {want_at} {want_error}",
                                    viol.at,
                                    expect_str(&s["expect"])
                                )
                            };
                            tally.refused += 1;
                            (agrees, why, json!({"result": result, "log": log}))
                        }
                    };
                    step.insert("encodable".into(), json!(true));
                    step.insert("clock".into(), json!(r.clock));
                    step.insert("bindings".into(), json!(r.bindings));
                    step.insert(
                        "recomputed".into(),
                        json!(r
                            .recomputed
                            .iter()
                            .map(|(k, (a, b))| (k.clone(), json!({"trace": a, "chain": b})))
                            .collect::<Map<_, _>>()),
                    );
                    step.insert("predicted".into(), predicted);
                    let listed = skips
                        .iter()
                        .find(|x| x.vector == name && x.category == Category::Disagreement);
                    match (agrees, listed) {
                        (false, None) => problems.push(format!("trace step {name} ({net}) disagrees, unlisted: {why}")),
                        (true, Some(_)) => problems.push(format!(
                            "trace step {name} ({net}) is listed as a disagreement, but the program agrees: \
                             take it out of testdata/conformance-skips.json"
                        )),
                        _ => {}
                    }
                    if !agrees {
                        tally.disagreements += 1;
                        seen_disagreements.insert(name.clone());
                    }
                    step.insert("agrees".into(), json!(agrees));
                    step.insert(
                        "disagreement".into(),
                        listed.map(|x| json!(x.reason)).unwrap_or(Value::Null),
                    );
                }
            }
            steps.push(Value::Object(step));
        }
        out.push(json!({
            "name": tname,
            "net": net,
            "tier": t["tier"],
            "initial": initial,
            "steps": steps,
        }));
    }
    for sk in &skips {
        if sk.category == Category::Disagreement
            && sk.vector.contains('#')
            && nets.contains(&sk.net)
            && !seen_disagreements.contains(&sk.vector)
        {
            problems.push(format!(
                "trace step {} is listed as a disagreement, but no trace has it",
                sk.vector
            ));
        }
    }
    if !problems.is_empty() {
        return Err(format!(
            "{}\nA disagreement is a finding: list each in testdata/conformance-skips.json with its reason",
            problems.join("\n")
        ));
    }
    let mut slices = Map::new();
    for n in &nets {
        slices.insert(n.clone(), json!(sha256_hex(slice(&v, n)?.as_bytes())));
    }
    let head = json!({
        "suite": suite(),
        "slices_sha256": slices,
        "genesis_args": trace::plan_genesis_args(plan),
        "invariants": invs.iter().map(|i| json!({
            "id": i["id"], "terms": i["terms"], "total": i["total"], "text": i["text"],
        })).collect::<Vec<_>>(),
        "traces": [],
    });
    Ok(Some((traces_text(&head, &out), tally)))
}
