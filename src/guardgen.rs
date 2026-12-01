//! Guard expression -> the program's checks, the counterpart of
//! pflow-solidity's `GuardTranslator` (and go-pflow's
//! `codegen/solidity/guardgen.go`).
//!
//! A Solidity guard can be translated on its own because Solidity reads
//! state by name (`balances[from]`). A Solana instruction reads a map entry
//! from an account it was handed, so translating a guard needs the schema:
//! which names are states, which are arguments, which are declared
//! bindings, and which entry account each index expression is. The
//! translator therefore takes the schema and translates an action's guard
//! in place.

use pflow_tokenmodel::Schema;

use crate::codegen;
use crate::plan::Plan;

pub struct GuardTranslator {
    plan: Plan,
}

impl GuardTranslator {
    pub fn new(schema: &Schema) -> Result<Self, String> {
        Ok(Self {
            plan: Plan::from_schema(schema)?,
        })
    }

    /// The checks for an action's access modifier and guard, one per
    /// top-level `&&` clause, as they appear in the generated handler: each
    /// clause is an `Option<bool>` (`None` is a CEL evaluation error).
    pub fn translate_guard(&self, action_id: &str) -> Result<Vec<String>, String> {
        let a = self
            .plan
            .actions
            .iter()
            .find(|a| a.id == action_id)
            .ok_or_else(|| format!("no action {action_id}"))?;
        let mut out = Vec::new();
        if let Some(acc) = &a.access {
            out.push(format!(
                "{} -> PflowError::{}",
                codegen::bexpr(&self.plan, a, &acc.expr),
                acc.error
            ));
        }
        for c in &a.clauses {
            out.push(format!(
                "{} -> PflowError::{}",
                codegen::bexpr(&self.plan, a, &c.expr),
                c.error
            ));
        }
        Ok(out)
    }

    /// The instruction arguments the action takes (from its arcs, its guard
    /// and its declared bindings), as `(schema name, Rust type)`, in
    /// signature order.
    pub fn extract_parameters(&self, action_id: &str) -> Result<Vec<(String, String)>, String> {
        let a = self
            .plan
            .actions
            .iter()
            .find(|a| a.id == action_id)
            .ok_or_else(|| format!("no action {action_id}"))?;
        Ok(a.params
            .iter()
            .map(|p| (p.name.clone(), self.plan.rust_ty(p.ty)))
            .collect())
    }
}
