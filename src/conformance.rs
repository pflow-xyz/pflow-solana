//! pflow-cel's conformance vectors, held against the generated programs.
//!
//! pflow-rs's `crates/pflow-cel/testdata/conformance.json` is a list of
//! proposed firings: a net, an input marking, a transition, its bindings,
//! the output marking the proposal claims, and pflow-cel's verdict. A
//! firing is valid iff the input enables the transition, the guard holds,
//! and the output is exactly the input plus the transition's effect.
//!
//! The file is vendored in `testdata/` and pinned by sha256
//! ([`VECTORS_SHA256`]): every function here refuses a file that drifted.
//! A generated program is held to the vectors of the net it was generated
//! from (matched by content, names aside). The verdict is the program's
//! own: its LiteSVM test ([`crate::testgen`]) writes `marking_in` into the
//! program's accounts, calls the instruction with the bindings and calls the
//! firing valid iff the program accepts it and its accounts then equal
//! `marking_out`. That verdict has to match pflow-cel's.
//!
//! This module only translates a vector into the program's terms (addresses
//! to test keys, nested maps to entry keys) and says when it cannot: a
//! negative or fractional amount, a missing argument or a malformed marking
//! has no encoding as a call to a typed instruction, so the program never
//! sees it, and the vector is a call that cannot be made.
//!
//! Vectors the backend cannot run, because their net is refused or the
//! program disagrees with pflow-cel, are listed with a reason in
//! `testdata/conformance-skips.json`. [`audit`] checks that every vector is
//! either run by a program or listed, and that each listed net is still
//! refused; the program's test checks each listed disagreement still
//! disagrees.

use std::collections::{BTreeMap, BTreeSet};

use pflow_tokenmodel::Schema;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::examples;
use crate::plan::{ActionPlan, Plan};
use crate::types::{StateTy, Ty};

/// The vectors, as committed in pflow-rs at the rev `Cargo.toml` pins.
pub const VECTORS: &str = include_str!("../testdata/conformance.json");

/// sha256 of [`VECTORS`]. A change to the file fails generation, `check`
/// and the tests until the new vectors are reviewed and this is updated.
pub const VECTORS_SHA256: &str = "408e941244762de2ce0604c8715655a5c0c04621f7b5e9a4013eab7e15ef07c6";

/// Where the vectors come from, for messages.
pub const VECTORS_SOURCE: &str = "pflow-rs crates/pflow-cel/testdata/conformance.json";

/// The committed skip list.
pub const SKIPS: &str = include_str!("../testdata/conformance-skips.json");

/// pflow-cel's zero address; it becomes `Pubkey::default()`.
pub const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";

/// The key that signs a vector with no `caller` binding.
pub const SIGNER: &str = "signer";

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

/// Why a vector is not held to the program it would run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// The generator refuses the net (a type or state with no Solana mapping).
    NetRefused,
    /// The generator refuses the net because of a guard it cannot translate.
    GuardUntranslatable,
    /// The program runs the vector and reaches a different verdict from
    /// pflow-cel. A finding, kept visible until one side changes.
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

/// A net's schema as the vectors carry it.
pub fn net_schema(vectors: &Value, net: &str) -> Result<Schema, String> {
    let s = vectors["nets"]
        .get(net)
        .and_then(|n| n.get("schema"))
        .ok_or_else(|| format!("the vectors have no net {net}"))?;
    serde_json::from_value(s.clone()).map_err(|e| format!("net {net}: {e}"))
}

/// Whether two schemas are the same net, names aside.
pub fn same_net(a: &Schema, b: &Schema) -> bool {
    let mut a = serde_json::to_value(a).unwrap();
    let mut b = serde_json::to_value(b).unwrap();
    a["name"] = Value::Null;
    b["name"] = Value::Null;
    a == b
}

/// The vectors' nets that are this schema.
pub fn nets_of(vectors: &Value, schema: &Schema) -> Vec<String> {
    let Some(nets) = vectors["nets"].as_object() else {
        return Vec::new();
    };
    nets.keys()
        .filter(|n| net_schema(vectors, n).is_ok_and(|s| same_net(&s, schema)))
        .cloned()
        .collect()
}

/// Addresses and integer keys a case mentions: the test's key pool.
#[derive(Default)]
struct Pool {
    addresses: BTreeSet<String>,
    ids: BTreeSet<u64>,
}

impl Pool {
    fn address(&mut self, v: &Value) -> Result<String, String> {
        let s = v.as_str().ok_or_else(|| format!("{v} is not an address"))?;
        self.address_str(s)
    }

    fn address_str(&mut self, s: &str) -> Result<String, String> {
        if s == ZERO_ADDRESS {
            return Ok("zero".into());
        }
        let hex = s.strip_prefix("0x").unwrap_or("");
        if hex.len() != 40 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(format!("{s:?} is not a canonical address"));
        }
        self.addresses.insert(s.to_string());
        Ok(s.to_string())
    }

    fn uint(&mut self, v: &Value) -> Result<u64, String> {
        v.as_u64().ok_or_else(|| format!("{v} is not a u64"))
    }

    /// A map key as pflow-cel writes it (a JSON object key).
    fn key(&mut self, t: Ty, k: &str) -> Result<String, String> {
        match t {
            Ty::Pubkey => self.address_str(k),
            Ty::U64 => {
                let canonical = k == "0"
                    || (!k.is_empty()
                        && !k.starts_with('0')
                        && k.bytes().all(|b| b.is_ascii_digit()));
                let n: u64 = k
                    .parse()
                    .ok()
                    .filter(|_| canonical)
                    .ok_or_else(|| format!("key {k:?} is not a canonical u64"))?;
                self.ids.insert(n);
                Ok(n.to_string())
            }
            Ty::Bool => match k {
                "true" | "false" => Ok(k.to_string()),
                _ => Err(format!("key {k:?} is not a bool")),
            },
        }
    }

    /// A value, as the test's state JSON holds it.
    fn leaf(&mut self, t: Ty, v: &Value) -> Result<Value, String> {
        Ok(match t {
            Ty::U64 => json!(self.uint(v)?),
            Ty::Pubkey => json!(self.address(v)?),
            Ty::Bool => json!(v.as_bool().ok_or_else(|| format!("{v} is not a bool"))?),
        })
    }
}

fn is_zero(v: &Value) -> bool {
    v == &json!(0) || v == &json!("zero") || v == &json!(false)
}

/// A pflow-cel marking as the program's state: scalars by place id, map
/// entries keyed `"k1,k2"` (the trace's format). Zero entries are dropped:
/// an absent entry reads as zero on both sides.
fn state(plan: &Plan, m: &Value, pool: &mut Pool) -> Result<Value, String> {
    let obj = m.as_object().ok_or("the marking is not an object")?;
    let mut out = Map::new();
    for (place, v) in obj {
        let si = plan
            .state(place)
            .ok_or_else(|| format!("{place}: the program has no such place"))?;
        let e = |err: String| format!("{place}: {err}");
        match &plan.states[si].ty {
            StateTy::Token => {
                out.insert(place.clone(), pool.leaf(Ty::U64, v).map_err(e)?);
            }
            StateTy::Scalar(t) => {
                out.insert(place.clone(), pool.leaf(*t, v).map_err(e)?);
            }
            StateTy::Map { keys, value } => {
                let mut entries = Map::new();
                walk(pool, keys, *value, v, &mut Vec::new(), &mut entries).map_err(e)?;
                out.insert(place.clone(), Value::Object(entries));
            }
        }
    }
    Ok(Value::Object(out))
}

fn walk(
    pool: &mut Pool,
    keys: &[Ty],
    value: Ty,
    v: &Value,
    prefix: &mut Vec<String>,
    out: &mut Map<String, Value>,
) -> Result<(), String> {
    if prefix.len() == keys.len() {
        let leaf = pool.leaf(value, v)?;
        if !is_zero(&leaf) {
            out.insert(prefix.join(","), leaf);
        }
        return Ok(());
    }
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{v} is not a map level"))?;
    for (k, child) in obj {
        let key = pool.key(keys[prefix.len()], k)?;
        prefix.push(key);
        walk(pool, keys, value, child, prefix, out)?;
        prefix.pop();
    }
    Ok(())
}

/// The bindings as the instruction's caller and arguments.
fn call(a: &ActionPlan, bindings: &Value, pool: &mut Pool) -> Result<(String, Value), String> {
    let b = bindings
        .as_object()
        .ok_or("the bindings are not an object")?;
    for k in b.keys() {
        if k != "caller" && a.param(k).is_none() {
            return Err(format!("binding {k}: `{}` takes no such argument", a.id));
        }
    }
    let caller = match b.get("caller") {
        None => SIGNER.to_string(),
        Some(v) => match pool.address(v).map_err(|e| format!("caller: {e}"))? {
            z if z == "zero" => return Err("caller: the zero address cannot sign".into()),
            k => k,
        },
    };
    let mut args = Map::new();
    for p in &a.params {
        let v = b
            .get(&p.name)
            .ok_or_else(|| format!("missing argument {}", p.name))?;
        let e = |err: String| format!("{}: {err}", p.name);
        let s = match p.ty {
            Ty::U64 => {
                let n = pool.uint(v).map_err(e)?;
                pool.ids.insert(n);
                n.to_string()
            }
            Ty::Pubkey => pool.address(v).map_err(e)?,
            Ty::Bool => v
                .as_bool()
                .ok_or_else(|| e(format!("{v} is not a bool")))?
                .to_string(),
        };
        args.insert(p.name.clone(), json!(s));
    }
    Ok((caller, Value::Object(args)))
}

/// One vector in the program's terms.
fn case(plan: &Plan, f: &Value, skip: Option<&Skip>) -> Value {
    let mut pool = Pool::default();
    let transition = f["transition"].as_str().unwrap_or_default();
    let mut c = json!({
        "name": f["name"],
        "net": f["net"],
        "transition": transition,
        "note": f["note"],
        "expect": f["expect"],
        "skip": skip.map(|s| json!({"category": s.category.as_str(), "reason": s.reason})),
    });
    let input = (|| -> Result<(String, Value, Value), String> {
        let a = plan
            .actions
            .iter()
            .find(|a| a.id == transition)
            .ok_or_else(|| format!("the program has no instruction `{transition}`"))?;
        let st =
            state(plan, &f["marking_in"], &mut pool).map_err(|e| format!("marking_in: {e}"))?;
        let (caller, args) = call(a, &f["bindings"], &mut pool)?;
        Ok((caller, args, st))
    })();
    match input {
        Err(e) => {
            c["encode_error"] = json!(e);
        }
        Ok((caller, args, st)) => {
            c["caller"] = json!(caller);
            c["args"] = args;
            c["state_in"] = st;
            match state(plan, &f["marking_out"], &mut pool) {
                Ok(out) => c["state_out"] = out,
                Err(e) => c["out_error"] = json!(format!("marking_out: {e}")),
            }
            pool.addresses.insert(SIGNER.to_string());
            c["addresses"] = json!(pool.addresses);
            c["ids"] = json!(pool.ids);
        }
    }
    c
}

/// The case file for a program: every vector over the net it was generated
/// from, in the program's terms. `None` when the vectors have no firing of
/// its net.
pub fn cases_json(plan: &Plan, schema: &Schema) -> Result<Option<String>, String> {
    let v = vectors()?;
    let skips = skips()?;
    let nets = nets_of(&v, schema);
    let firings: Vec<&Value> = v["firings"]
        .as_array()
        .ok_or("firings: not a list")?
        .iter()
        .filter(|f| {
            f["net"]
                .as_str()
                .is_some_and(|n| nets.iter().any(|x| x == n))
        })
        .collect();
    if firings.is_empty() {
        return Ok(None);
    }
    let mut cases = Vec::new();
    for f in firings {
        let name = f["name"].as_str().unwrap_or_default();
        let skip = skips.iter().find(|s| s.vector == name);
        if let Some(s) = skip {
            if s.category != Category::Disagreement {
                return Err(format!(
                    "testdata/conformance-skips.json: {name} is skipped as {}, but `{}` runs its net",
                    s.category.as_str(),
                    plan.crate_name
                ));
            }
        }
        cases.push(case(plan, f, skip));
    }
    let doc = json!({
        "about": format!(
            "pflow-cel's conformance vectors for `{}`, translated by pflow-solana from {VECTORS_SOURCE} \
             (testdata/conformance.json). Generated; do not edit. Addresses are test keys by name, \
             map entries are keyed \"k1,k2\", and absent entries are zero.",
            plan.crate_name
        ),
        "sha256": VECTORS_SHA256,
        "nets": nets,
        "cases": cases,
    });
    let mut s = serde_json::to_string_pretty(&doc).unwrap();
    s.push('\n');
    Ok(Some(s))
}

/// Where every vector goes.
#[derive(Debug, Default)]
pub struct Audit {
    /// Program -> the vectors its test runs.
    pub run: BTreeMap<String, Vec<String>>,
    /// Vectors not run, by skip category and reason.
    pub skipped: BTreeMap<(String, String), Vec<String>>,
    /// Vectors run that the skip list says disagree.
    pub disagreements: Vec<String>,
}

/// Accounts for every vector: run by the program generated from its net,
/// or listed in the skip list, and every listed refusal still a refusal.
pub fn audit() -> Result<Audit, String> {
    let v = vectors()?;
    let skips = skips()?;
    let programs = examples::all();
    let mut audit = Audit::default();
    let mut problems = Vec::new();

    // Which program, if any, runs each net; and each net's refusal.
    let mut runs: BTreeMap<String, String> = BTreeMap::new();
    let mut refusals: BTreeMap<String, String> = BTreeMap::new();
    for net in v["nets"].as_object().ok_or("nets: not an object")?.keys() {
        let schema = net_schema(&v, net)?;
        match programs.iter().find(|p| same_net(p, &schema)) {
            Some(p) => {
                runs.insert(net.clone(), p.name.clone());
            }
            None => match crate::generate(&schema) {
                Err(e) => {
                    refusals.insert(net.clone(), e);
                }
                Ok(_) => problems.push(format!(
                    "net {net} generates, but no example program is generated from it: add it to examples::all()"
                )),
            },
        }
    }

    let mut names = BTreeSet::new();
    for f in v["firings"].as_array().ok_or("firings: not a list")? {
        let name = f["name"].as_str().unwrap_or_default().to_string();
        let net = f["net"].as_str().unwrap_or_default();
        if !names.insert(name.clone()) {
            problems.push(format!("vector {name} appears twice"));
        }
        let skip = skips.iter().find(|s| s.vector == name);
        if let Some(s) = skip {
            if s.net != net {
                problems.push(format!(
                    "skip {name}: net is {net}, the list says {}",
                    s.net
                ));
            }
        }
        match (runs.get(net), skip) {
            (Some(program), None) => audit.run.entry(program.clone()).or_default().push(name),
            (Some(program), Some(s)) if s.category == Category::Disagreement => {
                audit.disagreements.push(name.clone());
                audit.run.entry(program.clone()).or_default().push(name);
            }
            (Some(program), Some(s)) => problems.push(format!(
                "{name} is skipped as {}, but `{program}` runs its net {net}: remove the skip",
                s.category.as_str()
            )),
            (None, None) => problems.push(format!(
                "{name}: no program runs net {net} and the skip list does not name it"
            )),
            (None, Some(s)) if s.category == Category::Disagreement => problems.push(format!(
                "{name} is listed as a disagreement, but no program runs net {net}"
            )),
            (None, Some(s)) => {
                let refusal = refusals.get(net).map(String::as_str).unwrap_or("");
                let want = s.refusal.as_deref().unwrap_or("");
                if !refusal.contains(want) {
                    problems.push(format!(
                        "{name}: the skip list expects net {net} refused with {want:?}, the generator says {refusal:?}"
                    ));
                }
                audit
                    .skipped
                    .entry((s.category.as_str().to_string(), s.reason.clone()))
                    .or_default()
                    .push(name);
            }
        }
    }
    for s in &skips {
        if !names.contains(&s.vector) {
            problems.push(format!("skip {}: no such vector", s.vector));
        }
    }
    if problems.is_empty() {
        Ok(audit)
    } else {
        Err(problems.join("\n"))
    }
}
