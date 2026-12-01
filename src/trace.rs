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
                json!(format!("0x{}", x.iter().map(|b| format!("{b:02x}")).collect::<String>()))
            }
        };
        out.push(key_string(&v)?);
    }
    Some(out)
}

/// What a view binding comes to over `m`, as the program computes it.
pub fn view_value(plan: &Plan, ap: &ActionPlan, v: &View, m: &Marking, b: &Bindings, now: i64) -> Option<i64> {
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
pub fn realize(plan: &Plan, ap: &ActionPlan, m: &Marking, b: &Bindings, clock_hint: i64) -> Realized {
    let mut out = b.clone();
    let mut recomputed = BTreeMap::new();
    let caller = b.get("caller").and_then(Value::as_str).unwrap_or("").to_string();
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
    if !ap.bindings.iter().any(|x| matches!(x.source, BindingSrc::Clock)) {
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
            BindingSrc::Signature(p) => {
                let owner = b
                    .get(&ap.params[p.owner].name)
                    .and_then(Value::as_str)
                    .unwrap_or(ZERO);
                let want = proposed.as_bool().unwrap_or(false);
                // The test signs with the owner's key; the zero address has none.
                json!(want && owner != ZERO && !owner.is_empty())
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
        Kind::InsufficientTokens | Kind::Inhibited => "NotEnabled".into(),
        Kind::CapacityExceeded => "CapacityExceeded".into(),
        Kind::Underflow => "Underflow".into(),
        Kind::Overflow => "Overflow".into(),
        Kind::MalformedBindings => "MalformedBindings".into(),
        Kind::GuardError => "GuardError".into(),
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
            g.conjuncts()
                .iter()
                .position(|c| eval::eval_guard(c, schema, &mc, b) == Ok(false))
                .map(|i| ap.clauses[i].error.clone())
                .ok_or("guard_false, but no clause is false")?
        }
        other => return Err(format!("{} has no program error ({v})", other.as_str())),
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
                out.insert(p.name.clone(), b.get(&p.name).cloned().unwrap_or(Value::Null));
            }
            json!({ "name": format!("{}Event", ap.camel), "fields": out })
        }
    })
}

/// Per-action counts in a trace: accepted, refused by error; and the net's
/// own constraints.
#[derive(Debug, Default, Clone)]
pub struct Coverage {
    pub ok: BTreeMap<String, usize>,
    pub refused: BTreeMap<String, BTreeMap<String, usize>>,
    /// constraint id -> (expr, markings checked, steps that broke it, why unchecked)
    pub constraints: BTreeMap<String, (String, usize, Vec<usize>, Option<String>)>,
}

/// Every map key path a marking holds, per place.
pub fn collect_keys(plan: &Plan, m: &Marking, out: &mut BTreeMap<String, BTreeSet<Vec<String>>>) {
    fn walk_keys(v: &Value, depth: usize, prefix: &mut Vec<String>, out: &mut BTreeSet<Vec<String>>) {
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
                walk_keys(v, keys.len(), &mut Vec::new(), out.entry(st.id.clone()).or_default());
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
    let seed = plan
        .net_id
        .bytes()
        .fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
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
                crate::plan::Op::Data { input, .. } | crate::plan::Op::Batch { input, .. } => *input,
            })
    };
    let done = |cov: &Coverage| {
        plan.actions.iter().all(|a| {
            cov.ok.get(&a.id).copied().unwrap_or(0) > 0
                && (!refusable(a) || cov.refused.contains_key(&a.id))
        })
    };

    let mut steps = Vec::new();
    let mut clock: i64 = 1;
    let mut seq: u64 = 0;
    let mut i = 0;
    while i < 4 * min_steps && (i < min_steps || !done(&cov)) {
        let mut t = rng.pick(&actions).clone();
        if t.starts_with("renounce") && !rng.chance(10) {
            t = rng.pick(&actions).clone();
        }
        // Past the minimum, favour the transitions not yet accepted.
        if i >= min_steps && rng.chance(50) {
            let missing: Vec<String> = actions
                .iter()
                .filter(|a| cov.ok.get(*a).copied().unwrap_or(0) == 0)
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
        let tries = if cov.ok.get(&t).copied().unwrap_or(0) == 0 { 40 } else { 1 };
        let mut attempt = None;
        for _ in 0..tries {
            let proposed = walk::propose_bindings(&mut rng, &rt, &t);
            let b = complete(plan, ap, &proposed);
            let r = realize(plan, ap, &before, &b, clock);
            let out = firing::propose(&inst, &capacity, &before, &t, &r.bindings, &Native);
            let ok = out.is_ok();
            attempt = Some((r, out));
            if ok {
                break;
            }
        }
        let (r, out) = attempt.unwrap();
        clock = r.clock;
        let bindings = r.bindings;
        let (expect, event, after) = match out {
            Ok(next) => {
                seq += 1;
                let ev = expected_event(plan, &inst, ap, &before, &bindings, seq)?;
                rt.set_marking_json(&next);
                *cov.ok.entry(t.clone()).or_default() += 1;
                check(&next, Some(i), &mut cov);
                ("ok".to_string(), ev, next)
            }
            Err(v) => {
                let e = expected_error(plan, &inst, ap, &before, &bindings, &v)
                    .map_err(|e| format!("step {i} ({t}): {e}"))?;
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
            "event": event,
            "changes": changes,
        }));
        i += 1;
    }
    let universe: Map<String, Value> = keys
        .into_iter()
        .map(|(k, v)| (k, json!(v.into_iter().collect::<Vec<_>>())))
        .collect();
    let _ = universe;
    let trace = json!({
        "program": plan.crate_name,
        "net": plan.net_id,
        "genesis_args": args,
        "genesis": genesis,
        "addresses": addrs,
        "steps": steps,
    });
    let complete = done(&cov);
    Ok((trace, cov, complete))
}
