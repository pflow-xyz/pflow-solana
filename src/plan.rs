//! A schema, resolved into what each instruction must do.
//!
//! [`Plan::from_schema`] reads a `pflow_tokenmodel::Schema` once and decides
//! everything the two consumers need: the instruction arguments and their
//! types, the map entries (PDAs) an instruction touches, the token checks,
//! the data operations and the guard clauses with every name resolved.
//! [`crate::codegen`] prints a plan as an Anchor program and
//! [`crate::harness::Machine`] executes the same plan off chain, so the two
//! cannot disagree about what a transition means: they only disagree if the
//! program misbehaves, which is what the generated parity tests look for.
//!
//! # Data-arc semantics
//!
//! A token state follows the Petri-net firing rule (weights, read and
//! inhibitor arcs); the reference machine fires it through
//! `pflow_tokenmodel::Runtime`. A data state follows tokenmodel's data-arc
//! rule, extended by type the way go-pflow's Solidity backend does:
//!
//! | arc                     | numeric (`uint256`)          | `address` / `bool`             |
//! |-------------------------|------------------------------|--------------------------------|
//! | state -> action (input) | `-= value`, reject on underflow | cleared to zero / `false`   |
//! | action -> state (output)| `+= value`, reject on overflow  | set to `value`              |
//!
//! `value` is the arc's `value` binding (an integer literal there is a
//! constant amount, as bitwrap's ERC-721 writes `"1"`); when it is empty, a numeric arc
//! moves its `weight` if one is declared and the `amount` argument
//! otherwise (tokenmodel's default), an `address` arc assigns `to` and a
//! `bool` arc assigns `isApproved` (the names ERC-721 and bitwrap-io's
//! templates use; pflow-solidity uses the same defaults).

use std::collections::{BTreeMap, HashMap};

use pflow_tokenmodel::{ArcType, Schema};

use crate::expr::{self, BinOp, Expr};
use crate::types::{camel, snake, StateTy, Ty};

/// Actions that only the program authority may call, as go-pflow's
/// Solidity backend marks them `onlyOwner`.
pub const PRIVILEGED_ACTIONS: &[&str] = &["mint", "tokenMint", "vaultHarvest"];

/// Argument order, shared with go-pflow's Solidity `formatParams` so the
/// two backends' signatures read the same; unknown names follow, sorted.
const PARAM_ORDER: &[&str] = &[
    "from",
    "to",
    "owner",
    "spender",
    "operator",
    "receiver",
    "beneficiary",
    "id",
    "tokenId",
    "amount",
    "assets",
    "shares",
    "approved",
    "isApproved",
    "nftAmount",
    "claimAmount",
    "unvestedAmount",
    "yieldAmount",
    "total",
    "start",
    "cliff",
    "end",
    "revocable",
];

#[derive(Debug, Clone)]
pub struct StatePlan {
    pub id: String,
    pub field: String,
    pub ty: StateTy,
    /// Initial tokens (token state) or initial value (numeric scalar).
    pub initial: i64,
    pub exported: bool,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub field: String,
    pub ty: Ty,
}

/// One key of a map entry, as the instruction knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRef {
    Caller,
    Param(usize),
    /// The current value of another entry (`operators[owners[tokenId]]`).
    Slot(usize),
    Zero(Ty),
    Int(u64),
}

/// A map entry an instruction reads or writes: one PDA account.
#[derive(Debug, Clone)]
pub struct Slot {
    pub state: usize,
    pub keys: Vec<KeyRef>,
    /// The account's field name in the `#[derive(Accounts)]` struct.
    pub field: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenCheckKind {
    /// Normal input arc: needs `>= weight`, consumes it.
    Consume,
    /// Read arc: needs `>= weight`, consumes nothing.
    Read,
    /// Inhibitor arc: needs `< weight`.
    Inhibit,
}

#[derive(Debug, Clone)]
pub struct TokenCheck {
    pub state: usize,
    pub weight: u64,
    pub kind: TokenCheckKind,
}

#[derive(Debug, Clone)]
pub enum Target {
    Scalar(usize),
    Slot(usize),
}

#[derive(Debug, Clone)]
pub enum Amount {
    Param(usize),
    Const(u64),
}

#[derive(Debug, Clone)]
pub enum ValueRef {
    Param(usize),
    Caller,
}

#[derive(Debug, Clone)]
pub enum Op {
    Consume { state: usize, weight: u64 },
    Produce { state: usize, weight: u64 },
    Sub { target: Target, amount: Amount },
    Add { target: Target, amount: Amount },
    Clear { target: Target },
    Assign { target: Target, value: ValueRef },
}

/// A guard expression with every name resolved and typed.
#[derive(Debug, Clone)]
pub enum RExpr {
    /// `l op r`; for a comparison, `operand` is the type both sides share.
    Bin {
        op: BinOp,
        l: Box<RExpr>,
        r: Box<RExpr>,
        operand: Ty,
    },
    Not(Box<RExpr>),
    Param(usize),
    Caller,
    /// A scalar data state or a token state on the marking account.
    Marking(usize),
    Slot(usize),
    Int(i128),
    Bool(bool),
    Zero,
}

#[derive(Debug, Clone)]
pub struct Clause {
    pub src: String,
    pub expr: RExpr,
    /// Error variant name, `{Action}Guard{n}`.
    pub error: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ActionPlan {
    pub id: String,
    pub fn_name: String,
    pub camel: String,
    pub params: Vec<Param>,
    pub slots: Vec<Slot>,
    pub guard: String,
    pub clauses: Vec<Clause>,
    pub checks: Vec<TokenCheck>,
    pub ops: Vec<Op>,
    pub privileged: bool,
}

impl ActionPlan {
    pub fn param(&self, name: &str) -> Option<usize> {
        self.params.iter().position(|p| p.name == name)
    }

    /// Whether any op writes a map entry (the instruction then needs the
    /// system program to create it).
    pub fn writes_entries(&self) -> bool {
        self.ops.iter().any(|op| match op {
            Op::Sub { target, .. }
            | Op::Add { target, .. }
            | Op::Clear { target }
            | Op::Assign { target, .. } => matches!(target, Target::Slot(_)),
            _ => false,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub name: String,
    pub version: String,
    pub crate_name: String,
    pub camel: String,
    pub states: Vec<StatePlan>,
    pub actions: Vec<ActionPlan>,
    pub constraints: Vec<(String, String)>,
}

/// The fixed error variants, before the per-clause ones. Their order is
/// their Anchor error code (6000 + index).
pub const BASE_ERRORS: &[(&str, &str)] = &[
    ("Unauthorized", "caller is not the program authority"),
    ("NotEnabled", "transition not enabled by the marking"),
    ("Underflow", "arithmetic underflow"),
    ("Overflow", "arithmetic overflow"),
    (
        "WrongAccount",
        "account does not match its PDA seeds or owner",
    ),
];

impl Plan {
    pub fn state(&self, id: &str) -> Option<usize> {
        self.states.iter().position(|s| s.id == id)
    }

    /// Every error variant in code order.
    pub fn errors(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = BASE_ERRORS
            .iter()
            .map(|(n, m)| (n.to_string(), m.to_string()))
            .collect();
        for a in &self.actions {
            for c in &a.clauses {
                v.push((c.error.clone(), c.message.clone()));
            }
        }
        v
    }

    pub fn error_code(&self, name: &str) -> Option<u32> {
        self.errors()
            .iter()
            .position(|(n, _)| n == name)
            .map(|i| 6000 + i as u32)
    }

    pub fn from_schema(schema: &Schema) -> Result<Plan, String> {
        let mut states = Vec::new();
        for st in &schema.states {
            let ty = if st.is_token() {
                StateTy::Token
            } else {
                StateTy::parse_data(&st.typ).map_err(|e| format!("state {}: {e}", st.id))?
            };
            let initial = match (&ty, &st.initial) {
                (StateTy::Token, _) => st.initial_tokens(),
                (StateTy::Scalar(Ty::U64), Some(v)) => v.as_i64().unwrap_or(0),
                (StateTy::Map { .. }, Some(v)) if v.as_object().is_some_and(|o| !o.is_empty()) => {
                    return Err(format!(
                        "state {}: a map with initial entries is not supported (initialize it empty and mint)",
                        st.id
                    ))
                }
                _ => 0,
            };
            if initial < 0 {
                return Err(format!("state {}: negative initial value", st.id));
            }
            states.push(StatePlan {
                id: st.id.clone(),
                field: snake(&st.id),
                ty,
                initial,
                exported: st.exported,
            });
        }

        let mut plan = Plan {
            name: schema.name.clone(),
            version: schema.version.clone(),
            crate_name: snake(&schema.name),
            camel: camel(&schema.name),
            states,
            actions: Vec::new(),
            constraints: schema
                .constraints
                .iter()
                .map(|c| (c.id.clone(), c.expr.clone()))
                .collect(),
        };

        for action in &schema.actions {
            let ap = plan_action(&plan, schema, action)
                .map_err(|e| format!("action {}: {e}", action.id))?;
            plan.actions.push(ap);
        }
        Ok(plan)
    }
}

/// An arc `value` that is an integer literal: a constant amount.
fn const_value(v: &str) -> Option<u64> {
    let v = v.trim();
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse().ok()
}

fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_builtin(name: &str) -> bool {
    matches!(name, "caller" | "true" | "false")
}

/// go-pflow's `inferParamType` name table: the fallback when neither an
/// arc nor the guard says what a name is.
fn fallback_ty(name: &str) -> Ty {
    match name {
        "from" | "to" | "owner" | "spender" | "operator" | "receiver" | "beneficiary"
        | "caller" => Ty::Pubkey,
        "approved" | "revocable" => Ty::Bool,
        _ => Ty::U64,
    }
}

struct Builder<'a> {
    plan: &'a Plan,
    types: HashMap<String, Ty>,
    seen: Vec<String>,
}

impl<'a> Builder<'a> {
    fn note_param(&mut self, name: &str) {
        if name != "caller" && !self.seen.iter().any(|s| s == name) {
            self.seen.push(name.to_string());
        }
    }

    fn set_ty(&mut self, name: &str, ty: Ty) -> Result<(), String> {
        if !is_ident(name) {
            return Err(format!("{name:?} is not a valid argument name"));
        }
        if name == "caller" {
            return if ty == Ty::Pubkey {
                Ok(())
            } else {
                Err(format!("caller is a Pubkey, used as {ty}"))
            };
        }
        self.note_param(name);
        match self.types.get(name) {
            Some(t) if *t != ty => Err(format!("{name} is used as both {t} and {ty}")),
            _ => {
                self.types.insert(name.to_string(), ty);
                Ok(())
            }
        }
    }

    fn is_param_ident<'e>(&self, e: &'e Expr) -> Option<&'e str> {
        match e {
            Expr::Ident(n) if self.plan.state(n).is_none() && !is_builtin(n) => Some(n),
            _ => None,
        }
    }

    /// One inference pass over a guard; returns the expression's type when
    /// known. Run to a fixpoint by the caller.
    fn infer(&mut self, e: &Expr) -> Result<Option<Ty>, String> {
        Ok(match e {
            Expr::Ident(n) if n == "caller" => Some(Ty::Pubkey),
            Expr::Ident(n) => {
                if let Some(si) = self.plan.state(n) {
                    match &self.plan.states[si].ty {
                        StateTy::Map { .. } => {
                            return Err(format!("map state {n} used without a key"))
                        }
                        t => Some(t.value_ty()),
                    }
                } else {
                    self.note_param(n);
                    self.types.get(n).copied()
                }
            }
            Expr::Int(_) => Some(Ty::U64),
            Expr::Bool(_) => Some(Ty::Bool),
            Expr::Str(_) => None,
            Expr::Call(f, args) => match (f.as_str(), args.as_slice()) {
                ("address", [Expr::Int(0)]) => Some(Ty::Pubkey),
                ("tokens", [Expr::Str(_)]) => Some(Ty::U64),
                _ => return Err(format!("call {e} is not translated")),
            },
            Expr::Not(inner) => {
                if let Some(n) = self.is_param_ident(inner) {
                    self.set_ty(n, Ty::Bool)?;
                }
                self.infer(inner)?;
                Some(Ty::Bool)
            }
            Expr::Index(..) => {
                let (root, keys) = e
                    .index_chain()
                    .ok_or_else(|| format!("index {e} must be state[key]..."))?;
                let si = self
                    .plan
                    .state(root)
                    .ok_or_else(|| format!("{root} is not a state"))?;
                let StateTy::Map { keys: kt, value } = self.plan.states[si].ty.clone() else {
                    return Err(format!("{root} is not a map"));
                };
                if keys.len() != kt.len() {
                    return Err(format!(
                        "{e}: {root} takes {} keys, got {} (partial reads are not translated)",
                        kt.len(),
                        keys.len()
                    ));
                }
                for (k, t) in keys.iter().zip(kt) {
                    if let Some(n) = self.is_param_ident(k) {
                        self.set_ty(n, t)?;
                    } else {
                        self.infer(k)?;
                    }
                }
                Some(value)
            }
            Expr::Bin(op, l, r) => {
                let lt = self.infer(l)?;
                let rt = self.infer(r)?;
                if op.is_comparison() {
                    if let (Some(n), Some(t)) = (self.is_param_ident(l), rt) {
                        self.set_ty(n, t)?;
                    }
                    if let (Some(n), Some(t)) = (self.is_param_ident(r), lt) {
                        self.set_ty(n, t)?;
                    }
                    Some(Ty::Bool)
                } else if op.is_arith() {
                    for side in [l, r] {
                        if let Some(n) = self.is_param_ident(side) {
                            self.set_ty(n, Ty::U64)?;
                        }
                    }
                    Some(Ty::U64)
                } else {
                    for side in [l, r] {
                        if let Some(n) = self.is_param_ident(side) {
                            self.set_ty(n, Ty::Bool)?;
                        }
                    }
                    Some(Ty::Bool)
                }
            }
        })
    }
}

fn plan_action(
    plan: &Plan,
    schema: &Schema,
    action: &pflow_tokenmodel::Action,
) -> Result<ActionPlan, String> {
    let guard_expr = if action.guard.trim().is_empty() {
        None
    } else {
        Some(expr::parse(&action.guard)?)
    };

    let inputs: Vec<_> = schema.input_arcs(&action.id);
    let outputs: Vec<_> = schema.output_arcs(&action.id);

    // ---- 1. argument names and types ----
    let mut b = Builder {
        plan,
        types: HashMap::new(),
        seen: Vec::new(),
    };
    let value_name = |arc: &pflow_tokenmodel::Arc, ty: Ty, is_output: bool| -> Option<String> {
        if !arc.value.is_empty() {
            // bitwrap's ERC-721 writes `value: "1"`: a constant, no argument.
            if ty == Ty::U64 && const_value(&arc.value).is_some() {
                return None;
            }
            return Some(arc.value.clone());
        }
        match ty {
            Ty::U64 if arc.weight > 0 => None,
            Ty::U64 => Some("amount".into()),
            Ty::Pubkey if is_output => Some("to".into()),
            // `isApproved`, not ERC-721's `approved`: go-pflow's ERC-721 net
            // also has a state named `approved` (agreed with pflow-solidity).
            Ty::Bool if is_output => Some("isApproved".into()),
            _ => None,
        }
    };
    for (arc, state_id, is_output) in inputs
        .iter()
        .map(|a| (*a, &a.source, false))
        .chain(outputs.iter().map(|a| (*a, &a.target, true)))
    {
        let si = plan
            .state(state_id)
            .ok_or_else(|| format!("arc touches unknown state {state_id}"))?;
        match &plan.states[si].ty {
            StateTy::Token => {
                if !arc.keys.is_empty() || !arc.value.is_empty() {
                    return Err(format!(
                        "token state {state_id}: arcs carry no keys or value"
                    ));
                }
            }
            StateTy::Scalar(t) => {
                if !arc.keys.is_empty() {
                    return Err(format!("scalar state {state_id} takes no keys"));
                }
                if let Some(v) = value_name(arc, *t, is_output) {
                    b.set_ty(&v, *t)?;
                }
            }
            StateTy::Map { keys, value } => {
                if arc.keys.len() != keys.len() {
                    return Err(format!(
                        "arc on {state_id} has {} keys, the map takes {}",
                        arc.keys.len(),
                        keys.len()
                    ));
                }
                for (k, t) in arc.keys.iter().zip(keys) {
                    b.set_ty(k, *t)?;
                }
                if let Some(v) = value_name(arc, *value, is_output) {
                    b.set_ty(&v, *value)?;
                }
            }
        }
    }
    if let Some(g) = &guard_expr {
        for _ in 0..3 {
            b.infer(g)?;
        }
    }
    for n in &b.seen {
        if plan.state(n).is_some() {
            return Err(format!("argument {n} has the name of a state"));
        }
    }
    let mut names = b.seen.clone();
    names.sort_by_key(|n| {
        (
            PARAM_ORDER
                .iter()
                .position(|o| o == n)
                .unwrap_or(PARAM_ORDER.len()),
            n.clone(),
        )
    });
    let params: Vec<Param> = names
        .iter()
        .map(|n| Param {
            name: n.clone(),
            field: snake(n),
            ty: b.types.get(n).copied().unwrap_or_else(|| fallback_ty(n)),
        })
        .collect();

    let mut ap = ActionPlan {
        id: action.id.clone(),
        fn_name: snake(&action.id),
        camel: camel(&action.id),
        params,
        slots: Vec::new(),
        guard: action.guard.clone(),
        clauses: Vec::new(),
        checks: Vec::new(),
        ops: Vec::new(),
        privileged: PRIVILEGED_ACTIONS.contains(&action.id.as_str()),
    };

    // ---- 2. arcs -> token checks and data ops (inputs, then outputs) ----
    let key_ref = |ap: &ActionPlan, k: &str| -> KeyRef {
        if k == "caller" {
            KeyRef::Caller
        } else {
            KeyRef::Param(ap.param(k).expect("arc key was recorded as a param"))
        }
    };
    let amount = |ap: &ActionPlan, arc: &pflow_tokenmodel::Arc| -> Amount {
        if let Some(n) = const_value(&arc.value) {
            Amount::Const(n)
        } else if !arc.value.is_empty() {
            Amount::Param(ap.param(&arc.value).unwrap())
        } else if arc.weight > 0 {
            Amount::Const(arc.weight as u64)
        } else {
            Amount::Param(ap.param("amount").unwrap())
        }
    };
    for arc in &inputs {
        let si = plan.state(&arc.source).unwrap();
        let st = plan.states[si].clone();
        match &st.ty {
            StateTy::Token => {
                let weight = arc.effective_weight() as u64;
                let kind = match arc.typ {
                    ArcType::Normal => TokenCheckKind::Consume,
                    ArcType::Read => TokenCheckKind::Read,
                    ArcType::Inhibitor => TokenCheckKind::Inhibit,
                };
                ap.checks.push(TokenCheck {
                    state: si,
                    weight,
                    kind,
                });
                if kind == TokenCheckKind::Consume {
                    ap.ops.push(Op::Consume { state: si, weight });
                }
            }
            StateTy::Scalar(t) | StateTy::Map { value: t, .. } => {
                let target = if matches!(st.ty, StateTy::Scalar(_)) {
                    Target::Scalar(si)
                } else {
                    let keys = arc.keys.iter().map(|k| key_ref(&ap, k)).collect();
                    Target::Slot(slot_for(&mut ap, plan, si, keys))
                };
                if *t == Ty::U64 {
                    let a = amount(&ap, arc);
                    ap.ops.push(Op::Sub { target, amount: a });
                } else {
                    ap.ops.push(Op::Clear { target });
                }
            }
        }
    }
    for arc in &outputs {
        let si = plan.state(&arc.target).unwrap();
        let st = plan.states[si].clone();
        match &st.ty {
            StateTy::Token => ap.ops.push(Op::Produce {
                state: si,
                weight: arc.effective_weight() as u64,
            }),
            StateTy::Scalar(t) | StateTy::Map { value: t, .. } => {
                let target = if matches!(st.ty, StateTy::Scalar(_)) {
                    Target::Scalar(si)
                } else {
                    let keys = arc.keys.iter().map(|k| key_ref(&ap, k)).collect();
                    Target::Slot(slot_for(&mut ap, plan, si, keys))
                };
                if *t == Ty::U64 {
                    let a = amount(&ap, arc);
                    ap.ops.push(Op::Add { target, amount: a });
                } else {
                    let name = value_name(arc, *t, true).unwrap();
                    let value = if name == "caller" {
                        ValueRef::Caller
                    } else {
                        ValueRef::Param(ap.param(&name).unwrap())
                    };
                    ap.ops.push(Op::Assign { target, value });
                }
            }
        }
    }

    // ---- 3. guard clauses, resolved ----
    if let Some(g) = &guard_expr {
        for (n, c) in g.clauses().into_iter().enumerate() {
            let expr = resolve(&mut ap, plan, c)?;
            if !matches!(type_of(&ap, plan, &expr), Ty::Bool) {
                return Err(format!("guard clause {c} is not boolean"));
            }
            ap.clauses.push(Clause {
                src: c.to_string(),
                message: clause_message(plan, c),
                error: format!("{}Guard{}", ap.camel, n),
                expr,
            });
        }
    }
    Ok(ap)
}

fn slot_for(ap: &mut ActionPlan, plan: &Plan, state: usize, keys: Vec<KeyRef>) -> usize {
    if let Some(i) = ap
        .slots
        .iter()
        .position(|s| s.state == state && s.keys == keys)
    {
        return i;
    }
    let mut field = plan.states[state].field.clone();
    for k in &keys {
        field.push('_');
        match k {
            KeyRef::Caller => field.push_str("caller"),
            KeyRef::Param(p) => field.push_str(ap.params[*p].field.trim_start_matches("r#")),
            KeyRef::Slot(s) => field.push_str(&ap.slots[*s].field),
            KeyRef::Zero(_) => field.push_str("zero"),
            KeyRef::Int(n) => field.push_str(&n.to_string()),
        }
    }
    ap.slots.push(Slot { state, keys, field });
    ap.slots.len() - 1
}

/// Types of the resolved expression (already checked by [`resolve`]).
pub fn type_of(ap: &ActionPlan, plan: &Plan, e: &RExpr) -> Ty {
    match e {
        RExpr::Bin { op, operand, .. } => {
            if op.is_arith() {
                *operand
            } else {
                Ty::Bool
            }
        }
        RExpr::Not(_) | RExpr::Bool(_) => Ty::Bool,
        RExpr::Param(p) => ap.params[*p].ty,
        RExpr::Caller | RExpr::Zero => Ty::Pubkey,
        RExpr::Marking(s) => plan.states[*s].ty.value_ty(),
        RExpr::Slot(s) => plan.states[ap.slots[*s].state].ty.value_ty(),
        RExpr::Int(_) => Ty::U64,
    }
}

fn resolve(ap: &mut ActionPlan, plan: &Plan, e: &Expr) -> Result<RExpr, String> {
    Ok(match e {
        Expr::Ident(n) if n == "caller" => RExpr::Caller,
        Expr::Ident(n) if n == "true" => RExpr::Bool(true),
        Expr::Ident(n) if n == "false" => RExpr::Bool(false),
        Expr::Ident(n) => {
            if let Some(si) = plan.state(n) {
                RExpr::Marking(si)
            } else {
                RExpr::Param(ap.param(n).ok_or_else(|| format!("unknown name {n}"))?)
            }
        }
        Expr::Int(n) => {
            if *n < 0 || *n > u64::MAX as i128 {
                return Err(format!("literal {n} is outside u64"));
            }
            RExpr::Int(*n)
        }
        Expr::Bool(b) => RExpr::Bool(*b),
        Expr::Str(s) => {
            return Err(format!(
                "string literal {s:?} is only valid in tokens(\"..\")"
            ))
        }
        Expr::Call(f, args) => match (f.as_str(), args.as_slice()) {
            ("address", [Expr::Int(0)]) => RExpr::Zero,
            ("tokens", [Expr::Str(p)]) => {
                let si = plan
                    .state(p)
                    .filter(|si| plan.states[*si].ty == StateTy::Token)
                    .ok_or_else(|| format!("tokens({p:?}): not a token state"))?;
                RExpr::Marking(si)
            }
            _ => return Err(format!("call {e} is not translated")),
        },
        Expr::Not(inner) => {
            let r = resolve(ap, plan, inner)?;
            if type_of(ap, plan, &r) != Ty::Bool {
                return Err(format!("!{inner}: operand is not boolean"));
            }
            RExpr::Not(Box::new(r))
        }
        Expr::Index(..) => {
            let (root, keys) = e.index_chain().unwrap();
            let si = plan.state(root).unwrap();
            let StateTy::Map { keys: kt, .. } = plan.states[si].ty.clone() else {
                unreachable!("checked during inference")
            };
            let mut refs = Vec::new();
            for (k, t) in keys.into_iter().zip(kt) {
                let r = match k {
                    Expr::Ident(n) if n == "caller" => KeyRef::Caller,
                    Expr::Ident(n) if plan.state(n).is_none() => {
                        KeyRef::Param(ap.param(n).ok_or_else(|| format!("unknown key {n}"))?)
                    }
                    Expr::Call(f, a) if f == "address" && a == &[Expr::Int(0)] => {
                        KeyRef::Zero(Ty::Pubkey)
                    }
                    Expr::Int(n) if *n >= 0 && *n <= u64::MAX as i128 => KeyRef::Int(*n as u64),
                    inner @ Expr::Index(..) => match resolve(ap, plan, inner)? {
                        RExpr::Slot(s) => KeyRef::Slot(s),
                        _ => unreachable!(),
                    },
                    other => return Err(format!("key {other} in {e} is not translated")),
                };
                let kty = match &r {
                    KeyRef::Caller | KeyRef::Zero(_) => Ty::Pubkey,
                    KeyRef::Param(p) => ap.params[*p].ty,
                    KeyRef::Slot(s) => plan.states[ap.slots[*s].state].ty.value_ty(),
                    KeyRef::Int(_) => Ty::U64,
                };
                if kty != t {
                    return Err(format!("{e}: key {k} is {kty}, the map key is {t}"));
                }
                refs.push(r);
            }
            RExpr::Slot(slot_for(ap, plan, si, refs))
        }
        Expr::Bin(op, l, r) => {
            let lr = resolve(ap, plan, l)?;
            let rr = resolve(ap, plan, r)?;
            let lt = type_of(ap, plan, &lr);
            let rt = type_of(ap, plan, &rr);
            if lt != rt {
                return Err(format!("{e}: compares {lt} with {rt}"));
            }
            match op {
                BinOp::And | BinOp::Or if lt != Ty::Bool => {
                    return Err(format!("{e}: {} needs booleans", op.symbol()))
                }
                o if o.is_arith() && lt != Ty::U64 => {
                    return Err(format!("{e}: arithmetic needs integers"))
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge if lt != Ty::U64 => {
                    return Err(format!("{e}: ordering needs integers"))
                }
                _ => {}
            }
            RExpr::Bin {
                op: *op,
                l: Box::new(lr),
                r: Box::new(rr),
                operand: lt,
            }
        }
    })
}

/// The message a failing clause reports: go-pflow's Solidity backend's
/// wording where it has one, else the clause itself.
fn clause_message(plan: &Plan, c: &Expr) -> String {
    let root = |e: &Expr| -> Option<String> { e.index_chain().map(|(r, _)| r.to_string()) };
    if let Expr::Bin(op, l, r) = c {
        match op {
            BinOp::Ge => {
                if let Some(rn) = root(l) {
                    if rn == "allowances" {
                        return "insufficient allowance".into();
                    }
                    if rn.to_lowercase().contains("balances") {
                        return "insufficient balance".into();
                    }
                }
            }
            BinOp::Ne if matches!(r.as_ref(), Expr::Call(f, a) if f == "address" && a == &[Expr::Int(0)]) => {
                return "zero address".into()
            }
            BinOp::Eq | BinOp::Or => {
                let s = c.to_string();
                if s.contains("caller") || s.contains("operators") || s.contains("pproved") {
                    return "not authorized".into();
                }
            }
            _ => {}
        }
    }
    let _ = plan;
    let s = c.to_string();
    if s.len() > 60 {
        "precondition failed".into()
    } else {
        s
    }
}

/// Every key tuple of a map over the test pool, in a stable order.
pub fn key_space(keys: &[Ty], addresses: &[String], ids: &[u64]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![vec![]];
    for k in keys {
        let options: Vec<String> = match k {
            Ty::Pubkey => addresses.to_vec(),
            Ty::U64 => ids.iter().map(|i| i.to_string()).collect(),
            Ty::Bool => vec!["false".into(), "true".into()],
        };
        out = out
            .into_iter()
            .flat_map(|prefix| {
                options.iter().map(move |o| {
                    let mut p = prefix.clone();
                    p.push(o.clone());
                    p
                })
            })
            .collect();
    }
    out
}

pub type Bindings = BTreeMap<String, String>;
