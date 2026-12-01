//! A program's interface as data (`spec.json`), for the generic LiteSVM
//! harness in `anchor/harness`.
//!
//! The harness is one hand-written test runner shared by every program. It
//! knows nothing about any net: it reads this spec to encode an
//! instruction's arguments (Borsh), derive the PDAs it passes, realize the
//! declared bindings (the clock, a permit signature, a receiver program, a
//! proof), decode the accounts back into a canonical marking and decode the
//! event. So everything a program's test asserts comes from the trace and
//! the vectors, and everything it knows about the program comes from here.

use serde_json::{json, Map, Value};

use crate::codegen::entry_ty;
use crate::plan::{
    ActionPlan, BatchKey, BindingSrc, EventPlan, InitVal, KeyRef, Lit, ParamKind, Plan,
};
use crate::types::StateTy;

fn lit_json(l: &Lit) -> Value {
    match l {
        Lit::Int(n) => json!(n),
        Lit::Bool(b) => json!(b),
        Lit::ZeroAddress => json!(crate::trace::ZERO),
        Lit::Bytes32(b) => json!(format!(
            "0x{}",
            b.iter().map(|x| format!("{x:02x}")).collect::<String>()
        )),
    }
}

fn key_json(ap: &ActionPlan, k: &KeyRef) -> Value {
    match k {
        KeyRef::Caller => json!({"caller": true}),
        KeyRef::Param(p) => json!({"param": ap.params[*p].name}),
        KeyRef::Slot(s) => json!({"slot": s}),
        KeyRef::Lit(l) => json!({"lit": lit_json(l)}),
    }
}

fn action_spec(plan: &Plan, a: &ActionPlan) -> Value {
    let args: Vec<Value> = a
        .params
        .iter()
        .map(|p| {
            json!({
                "name": p.name,
                "ty": plan.spec_ty(p.ty),
                "kind": match p.kind {
                    ParamKind::Net => "net",
                    ParamKind::CallbackData => "data",
                    ParamKind::Proof => "proof",
                },
            })
        })
        .collect();
    let slots: Vec<Value> = a
        .slots
        .iter()
        .map(|s| {
            json!({
                "state": plan.states[s.state].id,
                "keys": s.keys.iter().map(|k| key_json(a, k)).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut receivers = Vec::new();
    let mut permit = Value::Null;
    let mut proof = Value::Null;
    let mut views = Vec::new();
    for b in &a.bindings {
        match &b.source {
            BindingSrc::Callback(c) => receivers.push(json!({
                "binding": b.name,
                "param": a.params[c.receiver].name,
                "eoa_accepts": c.eoa_accepts,
                "method": c.method,
            })),
            BindingSrc::Signature(p) => {
                permit = json!({
                    "binding": b.name,
                    "owner": a.params[p.owner].name,
                    "spender": a.params[p.spender].name,
                    "value": a.params[p.value].name,
                    "deadline": a.params[p.deadline].name,
                    "nonce_slot": p.nonce,
                })
            }
            BindingSrc::Verifier { proof: arg } => {
                proof = json!({"binding": b.name, "arg": a.params[*arg].name})
            }
            BindingSrc::Clock => views.push(json!({"binding": b.name, "source": "clock"})),
            BindingSrc::View(_) => views.push(json!({"binding": b.name, "source": "view"})),
        }
    }
    let batch: Vec<Value> = a
        .ops
        .iter()
        .filter_map(|op| match op {
            crate::plan::Op::Batch {
                state,
                keys,
                arrays,
                ..
            } => Some(json!({
                "state": plan.states[*state].id,
                "keys": keys.iter().map(|k| match k {
                    BatchKey::Elem(p) => json!({"elem": a.params[*p].name}),
                    BatchKey::One(k) => key_json(a, k),
                }).collect::<Vec<_>>(),
                "arrays": arrays.iter().map(|p| a.params[*p].name.clone()).collect::<Vec<_>>(),
            })),
            _ => None,
        })
        .collect();
    let event = match &a.event {
        EventPlan::Declared { name, fields } if !name.is_empty() => json!({
            "name": name,
            "fields": fields.iter().map(|(n, _, t, _)| json!([n, plan.spec_ty(*t)])).collect::<Vec<_>>(),
        }),
        EventPlan::Declared { .. } => Value::Null,
        EventPlan::Legacy => {
            let mut fields = vec![json!(["seq", "u64"]), json!(["caller", "address"])];
            for p in &a.params {
                fields.push(json!([p.name, plan.spec_ty(p.ty)]));
            }
            json!({"name": format!("{}Event", a.camel), "fields": fields})
        }
    };
    json!({
        "fn": a.fn_name.trim_start_matches("r#"),
        "args": args,
        "slots": slots,
        "receivers": receivers,
        "permit": permit,
        "proof": proof,
        "clock": a.needs_clock(),
        "metadata": a.needs_metadata(plan),
        "instructions": a.needs_instructions(),
        "views": views,
        "batch": batch,
        "event": event,
    })
}

/// The spec of a program.
pub fn spec(plan: &Plan, program_id: &str) -> Value {
    let structs: Map<String, Value> = plan
        .structs
        .iter()
        .map(|s| {
            (
                s.name.clone(),
                json!(s
                    .fields
                    .iter()
                    .map(|f| json!([f.name, plan.spec_ty(f.ty)]))
                    .collect::<Vec<_>>()),
            )
        })
        .collect();
    let states: Vec<Value> = plan
        .states
        .iter()
        .map(|s| match &s.ty {
            StateTy::Token => json!({"id": s.id, "kind": "token", "ty": "u64"}),
            StateTy::Scalar(t) => json!({"id": s.id, "kind": "scalar", "ty": plan.spec_ty(*t)}),
            StateTy::Map { keys, value } => json!({
                "id": s.id,
                "kind": "map",
                "keys": keys.iter().map(|k| plan.spec_ty(*k)).collect::<Vec<_>>(),
                "ty": plan.spec_ty(*value),
                "entry": entry_ty(&s.id),
            }),
        })
        .collect();
    let iv = |v: &InitVal| match v {
        InitVal::Lit(l) => json!({"lit": lit_json(l)}),
        InitVal::Genesis(g) => json!({"genesis": plan.genesis[*g].name}),
    };
    let init_entries: Vec<Value> = plan
        .init_entries
        .iter()
        .map(|e| {
            json!({
                "state": plan.states[e.state].id,
                "keys": e.keys.iter().map(iv).collect::<Vec<_>>(),
            })
        })
        .collect();
    let actions: Map<String, Value> = plan
        .actions
        .iter()
        .map(|a| (a.id.clone(), action_spec(plan, a)))
        .collect();
    let views: Vec<Value> = plan
        .views
        .iter()
        .map(|v| {
            json!({
                "name": v.name,
                "fn": v.ap.fn_name.trim_start_matches("r#"),
                "args": v.ap.params.iter().map(|p| json!({"name": p.name, "ty": plan.spec_ty(p.ty)})).collect::<Vec<_>>(),
                "slots": v.ap.slots.iter().map(|s| json!({
                    "state": plan.states[s.state].id,
                    "keys": s.keys.iter().map(|k| key_json(&v.ap, k)).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "metadata": crate::codegen::view_needs_meta(v),
                "returns": v.spec_ret(),
            })
        })
        .collect();
    let metadata: Vec<Value> = plan
        .meta
        .iter()
        .map(|g| json!([plan.genesis[*g].name, plan.spec_ty(plan.genesis[*g].ty)]))
        .collect();
    let domain = plan
        .meta_name()
        .map(|g| json!({"genesis": plan.genesis[g].name}))
        .unwrap_or_else(|| json!({"lit": plan.crate_name}));
    let errors: Vec<Value> = plan
        .errors
        .iter()
        .enumerate()
        .map(|(i, e)| json!({"name": e.name, "code": 6000 + i, "kind": e.kind.as_str()}))
        .collect();
    json!({
        "program": plan.crate_name,
        "program_id": program_id,
        "net": plan.net_id,
        "name": plan.crate_name,
        "structs": structs,
        "states": states,
        "genesis": plan.genesis.iter().map(|g| json!({"name": g.name, "ty": plan.spec_ty(g.ty)})).collect::<Vec<_>>(),
        "init_entries": init_entries,
        "metadata": metadata,
        "permit_domain": domain,
        "genesis_args": crate::trace::plan_genesis_args(plan),
        "actions": actions,
        "views": views,
        "interfaces": !plan.interfaces.is_empty(),
        "events": plan.events.iter().map(|e| json!({
            "name": e.name,
            "fields": e.fields.iter().map(|(n, _, t)| json!([n, plan.spec_ty(*t)])).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "errors": errors,
    })
}
