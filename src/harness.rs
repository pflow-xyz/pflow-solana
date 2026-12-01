//! The reference: firing a plan off chain, and the trace the parity tests
//! replay against the program.
//!
//! [`Machine`] executes a [`Plan`] the way the net says it should run. Token
//! states are fired by `pflow_tokenmodel::Runtime`, pflow's own firing rule,
//! so a weight, read or inhibitor arc means exactly what it means in the
//! editor and in the simulator. Data states follow the typed data-arc rule
//! documented in [`crate::plan`]. Guards are evaluated over the same
//! resolved clauses the code generator prints.
//!
//! [`trace`] walks the machine through a seeded sequence of calls (valid
//! ones and ones that must be refused) and records, after every step, the
//! result and the whole state. The generated `tests/parity.rs` replays that
//! trace against the compiled program in LiteSVM and checks each step:
//! accepted or refused with the same error, the same state in every
//! account, the same event.

use std::collections::BTreeMap;

use pflow_tokenmodel::{Runtime, Schema};
use serde_json::{json, Map, Value};

use crate::expr::BinOp;
use crate::plan::{key_space, ActionPlan, Amount, KeyRef, Op, Plan, RExpr, Target, ValueRef};
use crate::types::{StateTy, Ty};

/// A value in the machine: integers are exact (`i128`), addresses are key
/// names from the test pool (`"k1"`) or `"zero"`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum V {
    U(i128),
    A(String),
    B(bool),
}

impl V {
    pub fn zero(t: Ty) -> V {
        match t {
            Ty::U64 => V::U(0),
            Ty::Pubkey => V::A("zero".into()),
            Ty::Bool => V::B(false),
        }
    }

    /// The value as a map key or argument string.
    pub fn key(&self) -> String {
        match self {
            V::U(n) => n.to_string(),
            V::A(a) => a.clone(),
            V::B(b) => b.to_string(),
        }
    }

    pub fn parse(t: Ty, s: &str) -> V {
        match t {
            Ty::U64 => V::U(s.parse().expect("integer argument")),
            Ty::Pubkey => V::A(s.to_string()),
            Ty::Bool => V::B(s == "true"),
        }
    }

    pub fn json(&self) -> Value {
        match self {
            V::U(n) => json!(*n as u64),
            V::A(a) => json!(a),
            V::B(b) => json!(b),
        }
    }
}

/// The whole state of one program instance.
#[derive(Debug, Clone, Default)]
pub struct World {
    /// Token and scalar states, by state index.
    pub marking: BTreeMap<usize, V>,
    /// Map entries `(state index, key strings)`; absent means zero.
    pub entries: BTreeMap<(usize, Vec<String>), V>,
    pub seq: u64,
}

pub struct Machine<'a> {
    pub plan: &'a Plan,
    pub schema: &'a Schema,
    pub authority: String,
    pub world: World,
}

/// The outcome of one call: `Ok` with the event, or the error variant.
pub type Outcome = Result<Value, String>;

impl<'a> Machine<'a> {
    pub fn new(plan: &'a Plan, schema: &'a Schema, authority: &str) -> Self {
        let mut world = World::default();
        for (i, s) in plan.states.iter().enumerate() {
            match s.ty {
                StateTy::Token => {
                    world.marking.insert(i, V::U(s.initial as i128));
                }
                StateTy::Scalar(t) => {
                    let v = if t == Ty::U64 {
                        V::U(s.initial as i128)
                    } else {
                        V::zero(t)
                    };
                    world.marking.insert(i, v);
                }
                StateTy::Map { .. } => {}
            }
        }
        Machine {
            plan,
            schema,
            authority: authority.into(),
            world,
        }
    }

    pub fn entry(&self, state: usize, keys: &[String]) -> V {
        let StateTy::Map { value, .. } = self.plan.states[state].ty else {
            panic!("not a map")
        };
        self.world
            .entries
            .get(&(state, keys.to_vec()))
            .cloned()
            .unwrap_or_else(|| V::zero(value))
    }

    /// Fires `action` with string arguments, as `caller`. On refusal the
    /// world is unchanged.
    pub fn fire(
        &mut self,
        action: usize,
        args: &BTreeMap<String, String>,
        caller: &str,
    ) -> Outcome {
        let ap = &self.plan.actions[action];
        let params: Vec<V> = ap
            .params
            .iter()
            .map(|p| V::parse(p.ty, &args[&p.name]))
            .collect();

        // 1. access control (go-pflow's onlyOwner list)
        if ap.privileged && caller != self.authority {
            return Err("Unauthorized".into());
        }

        // 2. the entries this call touches, keyed from the pre-state
        let mut slot_keys: Vec<Vec<String>> = Vec::new();
        for slot in &ap.slots {
            let keys = slot
                .keys
                .iter()
                .map(|k| match k {
                    KeyRef::Caller => caller.to_string(),
                    KeyRef::Param(p) => params[*p].key(),
                    KeyRef::Slot(s) => self.entry(ap.slots[*s].state, &slot_keys[*s]).key(),
                    KeyRef::Zero(_) => "zero".into(),
                    KeyRef::Int(n) => n.to_string(),
                })
                .collect();
            slot_keys.push(keys);
        }

        // 3. guard clauses, in order
        for c in &ap.clauses {
            match self.eval(ap, &c.expr, &params, caller, &slot_keys)? {
                V::B(true) => {}
                _ => return Err(c.error.clone()),
            }
        }

        // 4. the firing rule, by pflow's own runtime
        let mut rt = Runtime::new(self.schema.clone());
        rt.check_constraints = false;
        for (i, s) in self.plan.states.iter().enumerate() {
            if s.ty == StateTy::Token {
                if let V::U(n) = self.world.marking[&i] {
                    rt.set_tokens(&s.id, n as i64);
                }
            }
        }
        if !rt.enabled(&ap.id) {
            return Err("NotEnabled".into());
        }
        rt.execute(&ap.id).map_err(|_| "NotEnabled".to_string())?;

        // 5. data ops, in arc order, on a copy
        let mut next = self.world.clone();
        for (i, s) in self.plan.states.iter().enumerate() {
            if s.ty == StateTy::Token {
                let n = rt.tokens(&s.id) as i128;
                if n > u64::MAX as i128 {
                    return Err("Overflow".into());
                }
                next.marking.insert(i, V::U(n));
            }
        }
        for op in &ap.ops {
            let (target, new) = match op {
                Op::Consume { .. } | Op::Produce { .. } => continue,
                Op::Sub { target, amount } | Op::Add { target, amount } => {
                    let cur = match self.read_target(&next, ap, target, &slot_keys) {
                        V::U(n) => n,
                        _ => unreachable!(),
                    };
                    let a = match amount {
                        Amount::Param(p) => match &params[*p] {
                            V::U(n) => *n,
                            _ => unreachable!(),
                        },
                        Amount::Const(c) => *c as i128,
                    };
                    let v = if matches!(op, Op::Sub { .. }) {
                        cur - a
                    } else {
                        cur + a
                    };
                    if v < 0 {
                        return Err("Underflow".into());
                    }
                    if v > u64::MAX as i128 {
                        return Err("Overflow".into());
                    }
                    (target, V::U(v))
                }
                Op::Clear { target } => {
                    let t = self.target_ty(ap, target);
                    (target, V::zero(t))
                }
                Op::Assign { target, value } => {
                    let v = match value {
                        ValueRef::Caller => V::A(caller.into()),
                        ValueRef::Param(p) => params[*p].clone(),
                    };
                    (target, v)
                }
            };
            match target {
                Target::Scalar(s) => {
                    next.marking.insert(*s, new);
                }
                Target::Slot(s) => {
                    let key = (ap.slots[*s].state, slot_keys[*s].clone());
                    let zero = V::zero(self.target_ty(ap, target));
                    if new == zero {
                        next.entries.remove(&key);
                    } else {
                        next.entries.insert(key, new);
                    }
                }
            }
        }
        next.seq += 1;
        self.world = next;

        let mut ev = Map::new();
        ev.insert("seq".into(), json!(self.world.seq));
        ev.insert("caller".into(), json!(caller));
        for (p, v) in ap.params.iter().zip(&params) {
            ev.insert(p.name.clone(), v.json());
        }
        Ok(Value::Object(ev))
    }

    fn target_ty(&self, ap: &ActionPlan, t: &Target) -> Ty {
        match t {
            Target::Scalar(s) => self.plan.states[*s].ty.value_ty(),
            Target::Slot(s) => self.plan.states[ap.slots[*s].state].ty.value_ty(),
        }
    }

    fn read_target(&self, w: &World, ap: &ActionPlan, t: &Target, slot_keys: &[Vec<String>]) -> V {
        match t {
            Target::Scalar(s) => w.marking[s].clone(),
            Target::Slot(s) => {
                let key = (ap.slots[*s].state, slot_keys[*s].clone());
                w.entries
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| V::zero(self.target_ty(ap, t)))
            }
        }
    }

    fn eval(
        &self,
        ap: &ActionPlan,
        e: &RExpr,
        params: &[V],
        caller: &str,
        slot_keys: &[Vec<String>],
    ) -> Result<V, String> {
        Ok(match e {
            RExpr::Param(p) => params[*p].clone(),
            RExpr::Caller => V::A(caller.into()),
            RExpr::Marking(s) => self.world.marking[s].clone(),
            RExpr::Slot(s) => self.entry(ap.slots[*s].state, &slot_keys[*s]),
            RExpr::Int(n) => V::U(*n),
            RExpr::Bool(b) => V::B(*b),
            RExpr::Zero => V::A("zero".into()),
            RExpr::Not(inner) => match self.eval(ap, inner, params, caller, slot_keys)? {
                V::B(b) => V::B(!b),
                _ => unreachable!(),
            },
            RExpr::Bin { op, l, r, .. } => {
                // && and || short-circuit, as the generated Rust does.
                if matches!(op, BinOp::And | BinOp::Or) {
                    let lv = self.eval(ap, l, params, caller, slot_keys)? == V::B(true);
                    if (*op == BinOp::And && !lv) || (*op == BinOp::Or && lv) {
                        return Ok(V::B(lv));
                    }
                    return self.eval(ap, r, params, caller, slot_keys);
                }
                let lv = self.eval(ap, l, params, caller, slot_keys)?;
                let rv = self.eval(ap, r, params, caller, slot_keys)?;
                match (op, &lv, &rv) {
                    (BinOp::Eq, _, _) => V::B(lv == rv),
                    (BinOp::Ne, _, _) => V::B(lv != rv),
                    (_, V::U(a), V::U(b)) => match op {
                        BinOp::Lt => V::B(a < b),
                        BinOp::Le => V::B(a <= b),
                        BinOp::Gt => V::B(a > b),
                        BinOp::Ge => V::B(a >= b),
                        BinOp::Add => V::U(a.checked_add(*b).ok_or("Overflow")?),
                        BinOp::Sub => V::U(a.checked_sub(*b).ok_or("Overflow")?),
                        BinOp::Mul => V::U(a.checked_mul(*b).ok_or("Overflow")?),
                        _ => unreachable!(),
                    },
                    _ => unreachable!("type-checked in plan"),
                }
            }
        })
    }

    /// The state as the trace records it: every non-zero value.
    pub fn dump(&self) -> Value {
        let mut out = Map::new();
        for (i, s) in self.plan.states.iter().enumerate() {
            match &s.ty {
                StateTy::Token | StateTy::Scalar(_) => {
                    out.insert(s.id.clone(), self.world.marking[&i].json());
                }
                StateTy::Map { .. } => {
                    let mut m = Map::new();
                    for ((si, keys), v) in &self.world.entries {
                        if *si == i {
                            m.insert(keys.join(","), v.json());
                        }
                    }
                    out.insert(s.id.clone(), Value::Object(m));
                }
            }
        }
        Value::Object(out)
    }
}

/// The test pool: four addresses (k0 is the authority) and three ids.
pub const ADDRESSES: &[&str] = &["k0", "k1", "k2", "k3"];
pub const IDS: &[u64] = &[1, 2, 3];
const AMOUNTS: &[u64] = &[0, 1, 1, 1, 2, 3, 5, 10, 50, 1000];

/// xorshift64*, so a trace is a pure function of the schema name.
struct Rng(u64);

impl Rng {
    fn new(seed: &str) -> Rng {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in seed.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        Rng(h | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
    fn pick<'x, T>(&mut self, xs: &'x [T]) -> &'x T {
        &xs[self.below(xs.len())]
    }
}

/// Per-action counts in a trace: accepted, refused by reason; and how the
/// net's own constraints fared.
#[derive(Debug, Default, Clone)]
pub struct Coverage {
    pub ok: BTreeMap<String, usize>,
    pub refused: BTreeMap<String, BTreeMap<String, usize>>,
    pub constraints: Vec<ConstraintReport>,
}

#[derive(Debug, Clone)]
pub struct ConstraintReport {
    pub id: String,
    pub expr: String,
    /// States it was checked in (initial plus each accepted step).
    pub checked: usize,
    /// Trace step indexes where the net broke it.
    pub broken_at: Vec<usize>,
    /// Why it could not be checked, if it could not.
    pub unchecked: Option<String>,
}

/// Generates the trace for a plan: at least `min_steps` calls, continued
/// (up to `max_steps`) until every action has been both accepted and
/// refused. Deterministic.
pub fn trace(
    plan: &Plan,
    schema: &Schema,
    min_steps: usize,
    max_steps: usize,
) -> (Value, Coverage) {
    let mut rng = Rng::new(&plan.name);
    let mut m = Machine::new(plan, schema, ADDRESSES[0]);
    let mut steps = Vec::new();
    let mut cov = Coverage::default();
    let addr_pool: Vec<String> = ADDRESSES.iter().map(|s| s.to_string()).collect();

    // An action with no guard, no access rule, no token input and nothing
    // to underflow cannot be refused; it only needs to be accepted.
    let refusable = |a: &ActionPlan| {
        a.privileged
            || !a.clauses.is_empty()
            || !a.checks.is_empty()
            || a.ops.iter().any(|op| matches!(op, Op::Sub { .. }))
    };
    let done = |cov: &Coverage| {
        plan.actions.iter().all(|a| {
            cov.ok.get(&a.id).copied().unwrap_or(0) > 0
                && (!refusable(a) || cov.refused.contains_key(&a.id))
        })
    };

    let checks: Vec<Result<crate::constraints::Constraint, String>> = plan
        .constraints
        .iter()
        .map(|(id, e)| crate::constraints::Constraint::parse(id, e))
        .collect();
    cov.constraints = plan
        .constraints
        .iter()
        .zip(&checks)
        .map(|((id, e), c)| ConstraintReport {
            id: id.clone(),
            expr: e.clone(),
            checked: 0,
            broken_at: Vec::new(),
            unchecked: c.as_ref().err().cloned(),
        })
        .collect();
    let check = |m: &Machine, cov: &mut Coverage, step: Option<usize>| {
        for (c, r) in checks.iter().zip(cov.constraints.iter_mut()) {
            let Ok(c) = c else { continue };
            match c.holds(m) {
                Ok(true) => r.checked += 1,
                Ok(false) => {
                    r.checked += 1;
                    if let Some(s) = step {
                        r.broken_at.push(s);
                    }
                }
                Err(e) => r.unchecked = Some(e),
            }
        }
    };
    check(&m, &mut cov, None);

    let mut i = 0;
    while i < max_steps && (i < min_steps || !done(&cov)) {
        // Early on, favour actions that create state, so later calls have
        // something to move.
        let ai = if i < 10 && rng.chance(50) {
            plan.actions
                .iter()
                .position(|a| a.privileged)
                .unwrap_or_else(|| rng.below(plan.actions.len()))
        } else {
            rng.below(plan.actions.len())
        };
        let ap = &plan.actions[ai];
        let mut args = BTreeMap::new();
        for p in &ap.params {
            let v = match p.ty {
                Ty::Pubkey => {
                    if rng.chance(6) {
                        "zero".to_string()
                    } else {
                        rng.pick(ADDRESSES).to_string()
                    }
                }
                Ty::U64 => {
                    let is_id = ap.slots.iter().any(|s| {
                        s.keys
                            .iter()
                            .any(|k| *k == KeyRef::Param(ap.param(&p.name).unwrap()))
                    });
                    if is_id {
                        rng.pick(IDS).to_string()
                    } else {
                        rng.pick(AMOUNTS).to_string()
                    }
                }
                Ty::Bool => rng.chance(70).to_string(),
            };
            args.insert(p.name.clone(), v);
        }
        // The caller: usually the account the call acts for.
        let caller = if ap.privileged && rng.chance(65) {
            ADDRESSES[0].to_string()
        } else if let Some(owner) = ["from", "owner"]
            .iter()
            .find_map(|n| args.get(*n))
            .filter(|v| v.as_str() != "zero")
            .filter(|_| rng.chance(65))
        {
            owner.clone()
        } else {
            rng.pick(&addr_pool).clone()
        };

        let out = m.fire(ai, &args, &caller);
        let (result, event) = match &out {
            Ok(ev) => {
                *cov.ok.entry(ap.id.clone()).or_default() += 1;
                check(&m, &mut cov, Some(i));
                ("ok".to_string(), ev.clone())
            }
            Err(e) => {
                *cov.refused
                    .entry(ap.id.clone())
                    .or_default()
                    .entry(e.clone())
                    .or_default() += 1;
                (e.clone(), Value::Null)
            }
        };
        steps.push(json!({
            "action": ap.id,
            "caller": caller,
            "args": args,
            "result": result,
            "event": event,
            "state": m.dump(),
        }));
        i += 1;
    }

    let trace = json!({
        "program": plan.crate_name,
        "schema": plan.name,
        "authority": ADDRESSES[0],
        "addresses": ADDRESSES,
        "ids": IDS,
        "initial": Machine::new(plan, schema, ADDRESSES[0]).dump(),
        "steps": steps,
    });
    (trace, cov)
}

/// All keys of a map state over the pool, for the tests' full-state check.
pub fn pool_keys(keys: &[Ty]) -> Vec<Vec<String>> {
    let mut addrs: Vec<String> = ADDRESSES.iter().map(|s| s.to_string()).collect();
    // Entries keyed by the zero address are real state too (a transfer
    // whose guard does not exclude `to == address(0)` writes one).
    addrs.push("zero".into());
    key_space(keys, &addrs, IDS)
}
