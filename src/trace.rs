//! The reference: what the net says each call must do, by
//! `pflow_tokenmodel::firing`, and the trace the parity tests replay.
//!
//! Nothing here interprets the plan. A step is proposed by pflow-rs's own
//! client ([`walk::propose_bindings`], the one pflow-cel's conformance
//! generator walks with), fired by [`firing::propose`] with the native CEL
//! evaluator, and recorded with the canonical marking it reaches. The
//! program, in LiteSVM, has to reach the same verdict, the same error and
//! the same marking at every step.
//!
//! Two things are this backend's own. First, the declared bindings are
//! *realized* ([`realize`]): a view (`maxWithdraw`, `vestedAmount`) is
//! what the program computes from its accounts, a signature or a callback
//! answer is what the test can make the chain produce. Second, the error a
//! refused step must fail with ([`expected_error`]): the violation's kind,
//! and for `guard_false` the first false clause, as the program reports it.

use std::collections::{BTreeMap, BTreeSet};

use pflow_tokenmodel::firing::{self, eval, Bindings, Kind, Marking, Native, Violation};
use pflow_tokenmodel::standards::walk;
use pflow_tokenmodel::{acl, Runtime, Schema};
use serde_json::{json, Map, Value};

use crate::plan::{ActionPlan, BindingSrc, EventPlan, ParamKind, Plan, View};
use crate::types::{StateTy, Ty};

/// The zero address as the vectors and the walk write it.
pub const ZERO: &str = "0x0000000000000000000000000000000000000000";
pub const ZERO32: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";

/// The genesis arguments a program is initialized with: the walk's.
pub fn genesis_args(schema: &Schema) -> BTreeMap<String, Value> {
    let all = walk::genesis_args();
    schema
        .genesis
        .iter()
        .filter_map(|g| all.get(&g.name).map(|v| (g.name.clone(), v.clone())))
        .collect()
}

/// The walk's genesis arguments for a plan's parameters.
pub fn plan_genesis_args(plan: &Plan) -> BTreeMap<String, Value> {
    let all = walk::genesis_args();
    plan.genesis
        .iter()
        .filter_map(|g| all.get(&g.name).map(|v| (g.name.clone(), v.clone())))
        .collect()
}

/// A binding's zero, for an argument a proposal leaves out.
pub fn zero_of(_plan: &Plan, t: Ty) -> Value {
    match t {
        Ty::U64 => json!(0),
        Ty::Pubkey => json!(ZERO),
        Ty::Bool => json!(false),
        Ty::Bytes32 => json!(ZERO32),
        Ty::Struct(_) => json!({}),
        Ty::VecU64 => json!([]),
        Ty::Bytes => json!([]),
        Ty::Str => json!(""),
    }
}

/// Reads `place[k1][k2]..` from a canonical marking: absent is `Null`.
pub fn read(m: &Marking, place: &str, keys: &[String]) -> Value {
    let mut cur = m.get(place).cloned().unwrap_or(Value::Null);
    for k in keys {
        cur = cur.get(k).cloned().unwrap_or(Value::Null);
    }
    cur
}

/// A binding value as a map key, as the marking spells it.
pub fn key_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// An integer leaf (absent is zero).
fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}

/// The key path of slot `s` in `marking` under `b`, or `None` when a key
/// is not a scalar binding.
pub fn slot_keys(
    plan: &Plan,
    ap: &ActionPlan,
    s: usize,
    m: &Marking,
    b: &Bindings,
) -> Option<Vec<String>> {
    use crate::plan::{KeyRef, Lit};
    let slot = &ap.slots[s];
    let mut out = Vec::new();
    for k in &slot.keys {
        let v = match k {
            KeyRef::Caller => b.get("caller")?.clone(),
            KeyRef::Param(p) => b.get(&ap.params[*p].name)?.clone(),
            KeyRef::Slot(x) => {
                let ks = slot_keys(plan, ap, *x, m, b)?;
                let st = &plan.states[ap.slots[*x].state];
                let v = read(m, &st.id, &ks);
                if v.is_null() {
                    zero_of(plan, st.ty.value_ty())
                } else {
                    v
                }
            }
            KeyRef::Lit(Lit::Int(n)) => json!(n),
            KeyRef::Lit(Lit::Bool(x)) => json!(x),
            KeyRef::Lit(Lit::ZeroAddress) => json!(ZERO),
            KeyRef::Lit(Lit::Bytes32(x)) => {
                json!(format!(
                    "0x{}",
                    x.iter().map(|b| format!("{b:02x}")).collect::<String>()
                ))
            }
        };
        out.push(key_string(&v)?);
    }
    Some(out)
}

/// What a view binding comes to over `m`, as the program computes it.
pub fn view_value(
    plan: &Plan,
    ap: &ActionPlan,
    v: &View,
    m: &Marking,
    b: &Bindings,
    now: i64,
) -> Option<i64> {
    let slot_val = |s: usize| -> Option<Value> {
        let ks = slot_keys(plan, ap, s, m, b)?;
        Some(read(m, &plan.states[ap.slots[s].state].id, &ks))
    };
    let scalar = |s: usize| int(m.get(&plan.states[s].id).unwrap_or(&Value::Null));
    Some(match v {
        View::MaxWithdraw {
            balance,
            assets,
            supply,
        } => {
            let bal = int(&slot_val(*balance)?) as i128;
            let r = bal * (scalar(*assets) as i128 + 1) / (scalar(*supply) as i128 + 1);
            r.min(i64::MAX as i128) as i64
        }
        View::MaxRedeem { balance } => int(&slot_val(*balance)?),
        View::Vested { schedule } => {
            let s = slot_val(*schedule)?;
            vested(&s, now)
        }
    })
}

/// EIP-5725 `vestedPayout` over a schedule (JSON) at `now`.
pub fn vested(s: &Value, now: i64) -> i64 {
    let f = |n: &str| s.get(n).and_then(Value::as_i64).unwrap_or(0) as i128;
    let (total, start, end, revoked) = (f("total"), f("start"), f("end"), f("revokedAt"));
    let now = now as i128;
    let v = if revoked != 0 {
        total
    } else if now < start {
        0
    } else if now >= end {
        total
    } else {
        total * (now - start) / (end - start)
    };
    v.min(i64::MAX as i128) as i64
}

/// The smallest clock at which a schedule's vested amount is `target`.
fn solve_clock(s: &Value, target: i64) -> Option<i64> {
    let (mut lo, mut hi) = (0i64, 1i64 << 40);
    if vested(s, hi) < target {
        return None;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if vested(s, mid) >= target {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    (vested(s, lo) == target).then_some(lo)
}

/// A call as the chain will see it: the bindings with every declared one
/// at the value the program computes or the test produces, and the clock.
#[derive(Debug, Clone)]
pub struct Realized {
    pub bindings: Bindings,
    pub clock: i64,
    /// Declared bindings whose proposed value the chain cannot produce:
    /// name -> (proposed, realized).
    pub recomputed: BTreeMap<String, (Value, Value)>,
}

/// Realizes `b` for `ap` over the canonical marking `m`. `clock_hint` is
/// the clock to use when no binding fixes it.
pub fn realize(
    plan: &Plan,
    ap: &ActionPlan,
    m: &Marking,
    b: &Bindings,
    clock_hint: i64,
) -> Realized {
    let mut out = b.clone();
    let mut recomputed = BTreeMap::new();
    let caller = b
        .get("caller")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // The clock: `now` when the action declares it; else, for a vesting
    // view, the time at which the proposed vested amount is the real one.
    let mut clock = clock_hint;
    for bp in &ap.bindings {
        if matches!(bp.source, BindingSrc::Clock) {
            if let Some(n) = b.get(&bp.name).and_then(Value::as_i64) {
                clock = n.max(0);
            }
        }
    }
    if !ap
        .bindings
        .iter()
        .any(|x| matches!(x.source, BindingSrc::Clock))
    {
        for bp in &ap.bindings {
            if let BindingSrc::View(View::Vested { schedule }) = &bp.source {
                let want = b.get(&bp.name).and_then(Value::as_i64);
                if let (Some(want), Some(ks)) = (want, slot_keys(plan, ap, *schedule, m, b)) {
                    let s = read(m, &plan.states[ap.slots[*schedule].state].id, &ks);
                    if let Some(c) = solve_clock(&s, want) {
                        clock = c;
                    }
                }
            }
        }
    }
    for bp in &ap.bindings {
        let proposed = b.get(&bp.name).cloned().unwrap_or(Value::Null);
        let real: Value = match &bp.source {
            BindingSrc::Clock => json!(clock),
            BindingSrc::View(v) => match view_value(plan, ap, v, m, &out, clock) {
                Some(x) => json!(x),
                None => proposed.clone(),
            },
            BindingSrc::Signature(_) => {
                // The test signs the permit with the proposed signer's key,
                // so the program's recovered signer is that address; the
                // zero address has no key, and is what no signature gives.
                match proposed.as_str() {
                    Some(a) if a.len() == 42 && a.starts_with("0x") => json!(a),
                    _ => json!(ZERO),
                }
            }
            BindingSrc::Callback(c) => {
                let r = b
                    .get(&ap.params[c.receiver].name)
                    .and_then(Value::as_str)
                    .unwrap_or(ZERO);
                let want = proposed.as_bool().unwrap_or(false);
                // The zero address is never a program; the caller signs, so
                // it cannot be one either.
                if r == ZERO || r == caller {
                    json!(c.eoa_accepts)
                } else {
                    json!(want)
                }
            }
            BindingSrc::Verifier { .. } => json!(proposed.as_bool().unwrap_or(false)),
        };
        if real != proposed {
            recomputed.insert(bp.name.clone(), (proposed, real.clone()));
        }
        out.insert(bp.name.clone(), real);
    }
    Realized {
        bindings: out,
        clock,
        recomputed,
    }
}

/// The bindings with every argument the proposal left out at its zero, and
/// nothing the instruction does not take.
pub fn complete(plan: &Plan, ap: &ActionPlan, b: &Bindings) -> Bindings {
    let mut out = Bindings::new();
    if let Some(c) = b.get("caller") {
        out.insert("caller".into(), c.clone());
    }
    for p in &ap.params {
        if p.kind != ParamKind::Net {
            continue;
        }
        let v = b
            .get(&p.name)
            .cloned()
            .unwrap_or_else(|| zero_of(plan, p.ty));
        out.insert(p.name.clone(), v);
    }
    for bp in &ap.bindings {
        if let Some(v) = b.get(&bp.name) {
            out.insert(bp.name.clone(), v.clone());
        }
    }
    out
}

/// The error the program must fail with for a violation: its kind, and
/// for a false guard the first false clause.
pub fn expected_error(
    _plan: &Plan,
    schema: &Schema,
    ap: &ActionPlan,
    m: &Marking,
    b: &Bindings,
    v: &Violation,
) -> Result<String, String> {
    Ok(match v.kind {
        Kind::InsufficientTokens => "PflowInsufficientTokens".into(),
        Kind::Inhibited => "PflowInhibited".into(),
        Kind::CapacityExceeded => "PflowCapacityExceeded".into(),
        Kind::Underflow => "PflowUnderflow".into(),
        Kind::Overflow => "PflowOverflow".into(),
        Kind::MalformedBindings => "PflowMalformedBindings".into(),
        Kind::GuardError => "PflowGuardError".into(),
        Kind::Unauthorized => ap
            .access
            .as_ref()
            .map(|a| a.error.clone())
            .ok_or("unauthorized without an access modifier")?,
        Kind::GuardFalse => {
            let action = schema.action_by_id(&ap.id).unwrap();
            let g = acl::action_guard(schema, action)
                .map_err(|e| e.to_string())?
                .ok_or("guard_false without a guard")?;
            let mc = firing::canonical(schema, m);
            // The first clause that does not hold (false, or no value), as
            // `firing::failing_clause` names it and OpenZeppelin checks.
            g.conjuncts()
                .iter()
                .position(|c| eval::eval_guard(c, schema, &mc, b) != Ok(true))
                .map(|i| ap.clauses[i].error.clone())
                .ok_or("guard_false, but every clause holds")?
        }
        other => return Err(format!("{} has no program error ({v})", other.as_str())),
    })
}

/// The line the program logs before it returns a custom error, as the
/// harness checks it: `{"error": name, "args": [[type, value], ..]}`, the
/// arguments OpenZeppelin's error carries (over the input marking and the
/// bindings the program sees), or `PflowGuardFalse`'s clause index. `Null`
/// for a violation that is no custom error.
pub fn expected_log(
    schema: &Schema,
    ap: &ActionPlan,
    m: &Marking,
    b: &Bindings,
    v: &Violation,
) -> Result<Value, String> {
    let action = schema.action_by_id(&ap.id).unwrap();
    let mc = firing::canonical(schema, m);
    let ty = |t: Ty| match t {
        Ty::Pubkey => "pubkey",
        Ty::Bool => "bool",
        Ty::Bytes32 => "bytes32",
        _ => "u64",
    };
    let eval_arg = |src: &str, t: Ty| -> Result<Value, String> {
        let node = pflow_tokenmodel::guard::compile(src)
            .map_err(|e| format!("error argument {src}: {e}"))?
            .ok_or("an empty error argument")?;
        let is_zero_addr = matches!(&node, pflow_tokenmodel::guard::Node::Call { func, args }
            if func == "address" && matches!(args.first(), Some(pflow_tokenmodel::guard::Node::Number(0))));
        let v = if is_zero_addr {
            json!(ZERO)
        } else {
            let d = acl::desugar(&node, schema).map_err(|e| e.to_string())?;
            eval::eval_value(&d, schema, &mc, b).unwrap_or(Value::Null)
        };
        Ok(match (v, t) {
            (Value::Null, Ty::Pubkey) => json!(ZERO),
            (Value::Null, Ty::Bool) => json!(false),
            (Value::Null, Ty::Bytes32) => json!(ZERO32),
            (Value::Null, _) => json!(0),
            (v, _) => v,
        })
    };
    Ok(match v.kind {
        Kind::Unauthorized => {
            let acc = ap
                .access
                .as_ref()
                .ok_or("unauthorized without an access modifier")?;
            let mut args = vec![json!([
                "pubkey",
                b.get("caller").cloned().unwrap_or(json!(ZERO))
            ])];
            if acc.args.len() > 1 {
                if let Ok(acl::Access::OnlyRole(r)) = acl::parse_access(&action.access) {
                    args.push(json!(["bytes32", eval_arg(&r.to_string(), Ty::Bytes32)?]));
                }
            }
            json!({"error": acc.error, "args": args})
        }
        Kind::GuardFalse => {
            let g = acl::action_guard(schema, action)
                .map_err(|e| e.to_string())?
                .ok_or("guard_false without a guard")?;
            let i = g
                .conjuncts()
                .iter()
                .position(|c| eval::eval_guard(c, schema, &mc, b) != Ok(true))
                .ok_or("guard_false, but every clause holds")?;
            let c = &ap.clauses[i];
            let args: Vec<Value> = if c.error == crate::plan::GUARD_FALSE {
                vec![json!(["u64", i + 1])]
            } else {
                let srcs = action
                    .errors
                    .iter()
                    .find(|e| e.clause == i + 1)
                    .map(|e| e.args.clone())
                    .unwrap_or_default();
                srcs.iter()
                    .zip(&c.args)
                    .map(|(src, (_, t))| Ok(json!([ty(*t), eval_arg(src, *t)?])))
                    .collect::<Result<_, String>>()?
            };
            json!({"error": c.error, "args": args})
        }
        _ => Value::Null,
    })
}

/// The event a fired step emits, as JSON: field -> value.
pub fn expected_event(
    _plan: &Plan,
    schema: &Schema,
    ap: &ActionPlan,
    m: &Marking,
    b: &Bindings,
    seq: u64,
) -> Result<Value, String> {
    let action = schema.action_by_id(&ap.id).unwrap();
    Ok(match &ap.event {
        EventPlan::Declared { name, fields } if !name.is_empty() => {
            let binds = action.event_bindings.clone().unwrap_or_default();
            let mc = firing::canonical(schema, m);
            let mut out = Map::new();
            for (pname, _, _, _) in fields {
                let src = &binds[pname];
                let node = pflow_tokenmodel::guard::compile(src)
                    .map_err(|e| e.to_string())?
                    .ok_or("empty event binding")?;
                let node = acl::desugar(&node, schema).map_err(|e| e.to_string())?;
                let v = eval::eval_value(&node, schema, &mc, b)
                    .map_err(|e| format!("event {name}.{pname}: {e}"))?;
                out.insert(pname.clone(), v);
            }
            json!({ "name": name, "fields": out })
        }
        EventPlan::Declared { .. } => Value::Null,
        EventPlan::Legacy => {
            let mut out = Map::new();
            out.insert("seq".into(), json!(seq));
            out.insert("caller".into(), b["caller"].clone());
            for p in &ap.params {
                out.insert(
                    p.name.clone(),
                    b.get(&p.name).cloned().unwrap_or(Value::Null),
                );
            }
            json!({ "name": format!("{}Event", ap.camel), "fields": out })
        }
    })
}

/// The events a fired step emits after the declared one (`Action.emits`),
/// each when its condition holds over the input marking.
pub fn expected_emits(
    schema: &Schema,
    ap: &ActionPlan,
    m: &Marking,
    b: &Bindings,
) -> Result<Value, String> {
    let action = schema.action_by_id(&ap.id).unwrap();
    let mc = firing::canonical(schema, m);
    let eval_text = |src: &str| -> Result<Value, String> {
        let node = pflow_tokenmodel::guard::compile(src)
            .map_err(|e| e.to_string())?
            .ok_or("empty expression")?;
        let node = acl::desugar(&node, schema).map_err(|e| e.to_string())?;
        eval::eval_value(&node, schema, &mc, b).map_err(|e| format!("{src}: {e}"))
    };
    let mut out = Vec::new();
    for (em, plan_em) in action.emits.iter().zip(&ap.emits) {
        if !em.when.trim().is_empty() && eval_text(&em.when)? != json!(true) {
            continue;
        }
        let mut fields = Map::new();
        for (pname, _, _, _) in &plan_em.fields {
            fields.insert(pname.clone(), eval_text(&em.bindings[pname])?);
        }
        out.push(json!({"name": plan_em.name, "fields": fields}));
    }
    Ok(json!(out))
}

/// The events `initialize` emits (`Schema.genesis_events`).
pub fn genesis_events(plan: &Plan) -> Value {
    use crate::plan::Lit;
    let lit = |l: &Lit| match l {
        Lit::Int(n) => json!(n),
        Lit::Bool(b) => json!(b),
        Lit::ZeroAddress => json!(ZERO),
        Lit::Bytes32(x) => json!(format!(
            "0x{}",
            x.iter().map(|b| format!("{b:02x}")).collect::<String>()
        )),
    };
    json!(plan
        .genesis_events
        .iter()
        .map(|e| {
            let fields: Map<String, Value> = e
                .fields
                .iter()
                .map(|(n, _, _, l)| (n.clone(), lit(l)))
                .collect();
            json!({"name": e.name, "fields": fields})
        })
        .collect::<Vec<_>>())
}

/// What each declared view returns over the marking `m` of the
/// instantiated schema `inst`, for the calls the harness makes: each view
/// without parameters once; one with an id for an id the marking holds and
/// for one it does not. And the ERC-165 answers: every declared interface,
/// `0xffffffff` (never) and `0x00000000`.
pub fn view_checks(plan: &Plan, inst: &Schema, m: &Marking) -> Result<Value, String> {
    let mc = firing::canonical(inst, m);
    // Integer ids the marking holds as a map's first key.
    let mut ids: BTreeSet<i64> = BTreeSet::new();
    for st in &plan.states {
        if let StateTy::Map { keys, .. } = &st.ty {
            if keys.first() == Some(&Ty::U64) {
                if let Some(o) = mc.get(&st.id).and_then(Value::as_object) {
                    ids.extend(o.keys().filter_map(|k| k.parse::<i64>().ok()));
                }
            }
        }
    }
    let unknown = ids.iter().next_back().map_or(1, |x| x + 1);
    let mut calls = Vec::new();
    for v in &plan.views {
        let decl = inst
            .views
            .iter()
            .find(|d| d.name == v.name)
            .ok_or_else(|| format!("view {} is not in the instantiated schema", v.name))?;
        let arg_sets: Vec<Bindings> = match v.ap.params.as_slice() {
            [] => vec![Bindings::new()],
            [p] if p.ty == Ty::U64 => {
                let mut sets = Vec::new();
                for id in ids.iter().take(1).chain(std::iter::once(&unknown)) {
                    let mut b = Bindings::new();
                    b.insert(p.name.clone(), json!(id));
                    sets.push(b);
                }
                sets
            }
            _ => {
                return Err(format!(
                    "view {}: only no parameters or one integer id are checked",
                    v.name
                ))
            }
        };
        for b in arg_sets {
            let mut full = b.clone();
            full.insert("caller".into(), json!(ZERO));
            let expect = match &v.require {
                Some((src, _, err)) => {
                    let node = pflow_tokenmodel::guard::compile(src)
                        .map_err(|e| e.to_string())?
                        .ok_or("empty require")?;
                    let node = acl::desugar(&node, inst).map_err(|e| e.to_string())?;
                    if eval::eval_guard(&node, inst, &mc, &full) != Ok(true) {
                        Some(json!({"err": err}))
                    } else {
                        None
                    }
                }
                None => None,
            };
            let expect = match expect {
                Some(e) => e,
                None => json!({"ok": declared_view_value(&decl.value, &b)?}),
            };
            calls.push(json!({"view": v.name, "args": b, "expect": expect}));
        }
    }
    let mut ifaces: Vec<Value> = plan
        .interfaces
        .iter()
        .map(|(n, id)| json!({"name": n, "id": hex4(id), "expect": true}))
        .collect();
    if !plan.interfaces.is_empty() {
        for probe in [[0xff; 4], [0u8; 4]] {
            if !plan.interfaces.iter().any(|(_, id)| *id == probe) {
                ifaces.push(json!({"name": null, "id": hex4(&probe), "expect": false}));
            }
        }
    }
    Ok(json!({"views": calls, "interfaces": ifaces}))
}

fn hex4(id: &[u8; 4]) -> String {
    format!(
        "0x{}",
        id.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

/// An instantiated view's value (`"Pflow Token"`, `18`,
/// `concat("https://..", tokenId)`) for the arguments `b`.
fn declared_view_value(text: &str, b: &Bindings) -> Result<Value, String> {
    let t = text.trim();
    if let Some(inner) = t.strip_prefix("concat(").and_then(|r| r.strip_suffix(')')) {
        let (base, arg) = inner
            .rsplit_once(',')
            .ok_or_else(|| format!("{t}: not concat(base, id)"))?;
        let base: String =
            serde_json::from_str(base.trim()).map_err(|e| format!("{t}: base: {e}"))?;
        let id = b
            .get(arg.trim())
            .and_then(Value::as_i64)
            .ok_or_else(|| format!("{t}: no integer {}", arg.trim()))?;
        return Ok(json!(if base.is_empty() {
            String::new()
        } else {
            format!("{base}{id}")
        }));
    }
    serde_json::from_str(t).map_err(|e| format!("view value {t}: {e}"))
}

/// Per-action counts in a trace: accepted, refused by error; and the net's
/// own constraints.
#[derive(Debug, Default, Clone)]
pub struct Coverage {
    pub ok: BTreeMap<String, usize>,
    pub refused: BTreeMap<String, BTreeMap<String, usize>>,
    /// constraint id -> (expr, markings checked, steps that broke it, why unchecked)
    pub constraints: BTreeMap<String, (String, usize, Vec<usize>, Option<String>)>,
    /// action -> the address arguments an output arc writes that some
    /// accepted step bound to an address other than the caller's.
    pub distinct: BTreeMap<String, BTreeSet<String>>,
    /// action -> the guard clauses (1-based) some refused step failed at
    /// first.
    pub clauses: BTreeMap<String, BTreeSet<usize>>,
    /// action -> proposals left for seeking its addresses and clauses; at
    /// zero, what it has not found is taken as unreachable.
    pub budget: BTreeMap<String, usize>,
    /// action -> the bindings of its last accepted step.
    pub last_ok: BTreeMap<String, Bindings>,
}

/// Proposals a transition may spend seeking written addresses and clauses.
const SEEK_BUDGET: usize = 1200;

fn seeking(ap: &ActionPlan, cov: &Coverage) -> bool {
    cov.budget.get(&ap.id).copied().unwrap_or(SEEK_BUDGET) > 0
}

/// The guard clause (1-based) a refused firing fails at: the first that
/// does not hold, as `firing::failing_clause` names it.
pub fn first_failing_clause(
    schema: &Schema,
    ap: &ActionPlan,
    m: &Marking,
    b: &Bindings,
) -> Option<usize> {
    let action = schema.action_by_id(&ap.id)?;
    let g = acl::action_guard(schema, action).ok()??;
    let mc = firing::canonical(schema, m);
    g.conjuncts()
        .iter()
        .position(|c| eval::eval_guard(c, schema, &mc, b) != Ok(true))
        .map(|i| i + 1)
}

/// The clauses of `ap` no refused step has yet failed at first: a dropped
/// clause goes unnoticed unless some step is refused by it.
fn clause_needs(ap: &ActionPlan, cov: &Coverage) -> Vec<usize> {
    if !seeking(ap, cov) {
        return Vec::new();
    }
    let seen = cov.clauses.get(&ap.id);
    (1..=ap.clauses.len())
        .filter(|n| seen.is_none_or(|s| !s.contains(n)))
        .collect()
}

/// The address arguments an output arc writes (`to` into `owners`): a step
/// that writes the caller instead could pass unnoticed unless some accepted
/// step binds them to someone else.
pub fn written_addresses(ap: &ActionPlan) -> Vec<String> {
    use crate::plan::{ArcVal, Op};
    let mut out: Vec<String> = Vec::new();
    for op in &ap.ops {
        if let Op::Data {
            input: false,
            value: ArcVal::Param(p),
            ..
        } = op
        {
            let prm = &ap.params[*p];
            if prm.ty == Ty::Pubkey && !out.contains(&prm.name) {
                out.push(prm.name.clone());
            }
        }
    }
    out
}

/// The written address arguments of `ap` no accepted step has yet bound
/// apart from the caller.
fn distinct_needs(ap: &ActionPlan, cov: &Coverage) -> Vec<String> {
    if !seeking(ap, cov) {
        return Vec::new();
    }
    let seen = cov.distinct.get(&ap.id);
    written_addresses(ap)
        .into_iter()
        .filter(|n| seen.is_none_or(|s| !s.contains(n)))
        .collect()
}

/// Changes one binding of `b`: the caller or an address argument to an
/// address of `pool`, or an integer argument.
fn perturb(
    ap: &ActionPlan,
    b: &mut Bindings,
    pool: &[String],
    reads: &[String],
    rng: &mut walk::Rng,
) {
    let mut names: Vec<(String, Ty)> = vec![("caller".to_string(), Ty::Pubkey)];
    for p in &ap.params {
        if p.kind == ParamKind::Net && matches!(p.ty, Ty::Pubkey | Ty::U64) {
            names.push((p.name.clone(), p.ty));
        }
    }
    // Only the names the clause reads, when it reads any.
    let narrowed: Vec<(String, Ty)> = names
        .iter()
        .filter(|(n, _)| reads.contains(n))
        .cloned()
        .collect();
    if !narrowed.is_empty() {
        names = narrowed;
    }
    let (n, t) = rng.pick(&names).clone();
    let v = match t {
        Ty::Pubkey => {
            if n != "caller" && rng.chance(20) {
                json!(ZERO)
            } else {
                json!(rng.pick(pool))
            }
        }
        _ => {
            let cur = b.get(&n).and_then(Value::as_i64).unwrap_or(0);
            match rng.below(4) {
                0 => json!(cur.saturating_add(1)),
                1 => json!((cur - 1).max(0)),
                2 => json!(0),
                _ => json!(cur.saturating_mul(2).saturating_add(1000)),
            }
        }
    };
    b.insert(n, v);
}

/// The written address arguments `b` binds apart from its caller.
fn distinct_in(ap: &ActionPlan, b: &Bindings) -> Vec<String> {
    let caller = b.get("caller");
    written_addresses(ap)
        .into_iter()
        .filter(|n| {
            b.get(n)
                .is_some_and(|v| Some(v) != caller && v.as_str() != Some(ZERO))
        })
        .collect()
}

/// Every map key path a marking holds, per place.
pub fn collect_keys(plan: &Plan, m: &Marking, out: &mut BTreeMap<String, BTreeSet<Vec<String>>>) {
    fn walk_keys(
        v: &Value,
        depth: usize,
        prefix: &mut Vec<String>,
        out: &mut BTreeSet<Vec<String>>,
    ) {
        if depth == 0 {
            out.insert(prefix.clone());
            return;
        }
        if let Value::Object(o) = v {
            for (k, e) in o {
                prefix.push(k.clone());
                walk_keys(e, depth - 1, prefix, out);
                prefix.pop();
            }
        }
    }
    for st in &plan.states {
        if let StateTy::Map { keys, .. } = &st.ty {
            if let Some(v) = m.get(&st.id) {
                walk_keys(
                    v,
                    keys.len(),
                    &mut Vec::new(),
                    out.entry(st.id.clone()).or_default(),
                );
            }
        }
    }
}

/// Every address string in a JSON value (keys included).
pub fn collect_addresses(v: &Value, out: &mut BTreeSet<String>) {
    let is_addr = |s: &str| s.len() == 42 && s.starts_with("0x");
    match v {
        Value::String(s) if is_addr(s) => {
            out.insert(s.clone());
        }
        Value::Object(o) => {
            for (k, e) in o {
                if is_addr(k) {
                    out.insert(k.clone());
                }
                collect_addresses(e, out);
            }
        }
        Value::Array(a) => {
            for e in a {
                collect_addresses(e, out);
            }
        }
        _ => {}
    }
}

/// The reference trace for a plan: a seeded walk from genesis, every step
/// fired by `pflow_tokenmodel::firing`. Continues past `min_steps` (up to
/// four times as many) until every action has been accepted and, where it
/// can be, refused. Deterministic.
pub fn trace(plan: &Plan, schema: &Schema, min_steps: usize) -> Result<(Value, Coverage), String> {
    // A walk that misses a transition is tried again with the next seed;
    // the first that covers every one wins, else the one that covers most.
    let mut best: Option<(usize, Value, Coverage)> = None;
    for k in 0..8u64 {
        let (t, cov, done) = trace_seed(plan, schema, min_steps, k)?;
        if done {
            return Ok((t, cov));
        }
        let covered = plan
            .actions
            .iter()
            .filter(|a| cov.ok.get(&a.id).copied().unwrap_or(0) > 0)
            .count();
        if best.as_ref().is_none_or(|(c, _, _)| covered > *c) {
            best = Some((covered, t, cov));
        }
    }
    let (_, t, cov) = best.unwrap();
    Ok((t, cov))
}

fn trace_seed(
    plan: &Plan,
    schema: &Schema,
    min_steps: usize,
    k: u64,
) -> Result<(Value, Coverage, bool), String> {
    let schema = &crate::plan::normalize(schema);
    let args = genesis_args(schema);
    let inst = schema
        .instantiate(&args)
        .map_err(|e| format!("instantiate: {e}"))?;
    let mut rt = Runtime::new(inst.clone());
    let capacity: BTreeMap<String, i64> = BTreeMap::new();
    let seed = plan.net_id.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    let mut rng = walk::Rng((seed ^ k.wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1);
    let actions: Vec<String> = inst.actions.iter().map(|a| a.id.clone()).collect();
    let genesis = firing::canonical(&inst, &rt.marking_json());
    let mut cov = Coverage::default();
    for c in &inst.constraints {
        cov.constraints
            .insert(c.id.clone(), (c.expr.clone(), 0, Vec::new(), None));
    }
    let check = |m: &Marking, step: Option<usize>, cov: &mut Coverage| {
        for c in &inst.constraints {
            let e = cov.constraints.get_mut(&c.id).unwrap();
            match firing::constraint::check(&inst, &c.expr, m) {
                Ok(true) => e.1 += 1,
                Ok(false) => {
                    e.1 += 1;
                    if let Some(s) = step {
                        e.2.push(s);
                    }
                }
                Err(err) => e.3 = Some(err),
            }
        }
    };
    check(&genesis, None, &mut cov);

    let mut keys: BTreeMap<String, BTreeSet<Vec<String>>> = BTreeMap::new();
    let mut addrs: BTreeSet<String> = BTreeSet::new();
    collect_keys(plan, &genesis, &mut keys);
    collect_addresses(&json!(genesis), &mut addrs);
    for v in args.values() {
        collect_addresses(v, &mut addrs);
    }

    // An action with no access rule, guard, token input, or arc that can
    // underflow can only be accepted.
    let refusable = |a: &ActionPlan| {
        a.access.is_some()
            || !a.clauses.is_empty()
            || !a.checks.is_empty()
            || a.ops.iter().any(|op| match op {
                crate::plan::Op::Data { input, .. } | crate::plan::Op::Batch { input, .. } => {
                    *input
                }
            })
    };
    // Every transition accepted and, where it can be, refused: a seed that
    // misses one is tried again with the next.
    let basic = |cov: &Coverage| {
        plan.actions.iter().all(|a| {
            cov.ok.get(&a.id).copied().unwrap_or(0) > 0
                && (!refusable(a) || cov.refused.contains_key(&a.id))
        })
    };
    // And each written address bound apart from the caller, which only
    // lengthens the walk (some are rare: a revoke that moves a member).
    let done = |cov: &Coverage| {
        basic(cov)
            && plan
                .actions
                .iter()
                .all(|a| distinct_needs(a, cov).is_empty() && clause_needs(a, cov).is_empty())
    };

    let mut steps = Vec::new();
    let mut clock: i64 = 1;
    let mut seq: u64 = 0;
    let mut i = 0;
    // The walk runs its minimum, then on (up to four times as long) until
    // every transition is accepted and refused, and on (up to twice as
    // long) for the written addresses and the clauses.
    while i < min_steps || (i < 4 * min_steps && !basic(&cov)) || (i < 2 * min_steps && !done(&cov))
    {
        let mut t = rng.pick(&actions).clone();
        if t.starts_with("renounce") && !rng.chance(10) {
            t = rng.pick(&actions).clone();
        }
        // Past the minimum, favour the transitions not yet accepted.
        if i >= min_steps && rng.chance(50) {
            let missing: Vec<String> = actions
                .iter()
                .filter(|a| {
                    cov.ok.get(*a).copied().unwrap_or(0) == 0 || {
                        let ap = plan.actions.iter().find(|x| &x.id == *a).unwrap();
                        !distinct_needs(ap, &cov).is_empty() || !clause_needs(ap, &cov).is_empty()
                    }
                })
                .cloned()
                .collect();
            if !missing.is_empty() {
                t = rng.pick(&missing).clone();
            }
        }
        let ap = plan.actions.iter().find(|a| a.id == t).unwrap();
        let before = firing::canonical(&inst, &rt.marking_json());
        // A transition never accepted yet gets a few proposals, as a client
        // retries; the first the net accepts is the step.
        // So does one whose written addresses were only ever the caller's.
        // And one with a guard clause no step has yet been refused by first:
        // the proposal refused there is the step.
        let needs = distinct_needs(ap, &cov);
        let cneeds = clause_needs(ap, &cov);
        let never_ok = cov.ok.get(&t).copied().unwrap_or(0) == 0;
        let tries = if never_ok || !needs.is_empty() || !cneeds.is_empty() {
            40
        } else {
            1
        };
        if !needs.is_empty() || !cneeds.is_empty() {
            let left = cov.budget.entry(t.clone()).or_insert(SEEK_BUDGET);
            *left = left.saturating_sub(tries);
        }
        let mut chosen = None;
        let mut attempt = None;
        let mut accepted = None;
        let pool: Vec<String> = addrs
            .iter()
            .filter(|a| a.as_str() != ZERO)
            .cloned()
            .collect();
        for k in 0..tries {
            // The zero address cannot sign a transaction: a proposal with it
            // as the caller is proposed again (the walk's pool includes it).
            let mut proposed = walk::propose_bindings(&mut rng, &rt, &t);
            for _ in 0..64 {
                if proposed.get("caller").and_then(Value::as_str) != Some(ZERO) {
                    break;
                }
                proposed = walk::propose_bindings(&mut rng, &rt, &t);
            }
            if proposed.get("caller").and_then(Value::as_str) == Some(ZERO) {
                return Err(format!(
                    "step {i} ({t}): the walk proposes only the zero address as the caller"
                ));
            }
            let mut b = complete(plan, ap, &proposed);
            // A client proposes what it expects to fire (a transfer from the
            // caller). To find the refusals a clause gives, half the retries
            // change one binding: the caller or an address to another known
            // address, an integer to a nearby or an extreme value.
            // Most of them start from the last accepted call, so the change
            // isolates the clause it breaks.
            if !cneeds.is_empty() && k % 2 == 1 && !pool.is_empty() {
                if let Some(base) = cov.last_ok.get(&t) {
                    if rng.chance(75) {
                        b = complete(plan, ap, base);
                    }
                }
                // Change a binding the needed clause reads.
                let c = *rng.pick(&cneeds);
                let src = &ap.clauses[c - 1].src;
                let reads: Vec<String> = std::iter::once("caller".to_string())
                    .chain(ap.params.iter().map(|p| p.name.clone()))
                    .filter(|n| {
                        src.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                            .any(|w| w == n)
                    })
                    .collect();
                perturb(ap, &mut b, &pool, &reads, &mut rng);
            }
            let r = realize(plan, ap, &before, &b, clock);
            let out = firing::propose(&inst, &capacity, &before, &t, &r.bindings, &Native);
            let ok = out.is_ok();
            let covers = match &out {
                Ok(_) => {
                    (never_ok && needs.is_empty())
                        || distinct_in(ap, &r.bindings)
                            .iter()
                            .any(|n| needs.contains(n))
                }
                Err(v) => {
                    v.kind == Kind::GuardFalse
                        && first_failing_clause(&inst, ap, &before, &r.bindings)
                            .is_some_and(|c| cneeds.contains(&c))
                }
            };
            if covers {
                chosen = Some((r, out));
                break;
            }
            if ok && accepted.is_none() {
                accepted = Some((r, out));
            } else {
                attempt = Some((r, out));
            }
        }
        let (r, out) = chosen.or(accepted).or(attempt).unwrap();
        clock = r.clock;
        let bindings = r.bindings;
        let mut emitted = json!([]);
        let mut log = Value::Null;
        let (expect, event, after) = match out {
            Ok(next) => {
                seq += 1;
                let ev = expected_event(plan, &inst, ap, &before, &bindings, seq)?;
                emitted = expected_emits(&inst, ap, &before, &bindings)?;
                rt.set_marking_json(&next);
                *cov.ok.entry(t.clone()).or_default() += 1;
                for n in distinct_in(ap, &bindings) {
                    cov.distinct.entry(t.clone()).or_default().insert(n);
                }
                cov.last_ok.insert(t.clone(), bindings.clone());
                check(&next, Some(i), &mut cov);
                ("ok".to_string(), ev, next)
            }
            Err(v) => {
                let e = expected_error(plan, &inst, ap, &before, &bindings, &v)
                    .map_err(|e| format!("step {i} ({t}): {e}"))?;
                log = expected_log(&inst, ap, &before, &bindings, &v)
                    .map_err(|e| format!("step {i} ({t}): {e}"))?;
                if v.kind == Kind::GuardFalse {
                    if let Some(c) = first_failing_clause(&inst, ap, &before, &bindings) {
                        cov.clauses.entry(t.clone()).or_default().insert(c);
                    }
                }
                *cov.refused
                    .entry(t.clone())
                    .or_default()
                    .entry(e.clone())
                    .or_default() += 1;
                (e, Value::Null, before.clone())
            }
        };
        collect_keys(plan, &after, &mut keys);
        collect_addresses(&json!(bindings), &mut addrs);
        collect_addresses(&json!(after), &mut addrs);
        // Only the places the step changed: the harness rebuilds the rest.
        let changes: Map<String, Value> = after
            .iter()
            .filter(|(k, v)| before.get(*k) != Some(*v))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        steps.push(json!({
            "action": t,
            "bindings": bindings,
            "clock": clock,
            "expect": expect,
            "log": log,
            "event": event,
            "emitted": emitted,
            "changes": changes,
        }));
        i += 1;
    }
    let last = firing::canonical(&inst, &rt.marking_json());
    let checks = view_checks(plan, &inst, &last)?;
    let trace = json!({
        "program": plan.crate_name,
        "net": plan.net_id,
        "genesis_args": args,
        "genesis": genesis,
        "genesis_events": genesis_events(plan),
        "addresses": addrs,
        "steps": steps,
        "views": checks["views"],
        "interfaces": checks["interfaces"],
    });
    let complete = basic(&cov);
    Ok((trace, cov, complete))
}
