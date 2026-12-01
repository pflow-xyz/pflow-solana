//! Guard expression -> `require!`, the counterpart of pflow-solidity's
//! `GuardTranslator` (and go-pflow's `codegen/solidity/guardgen.go`).
//!
//! A Solidity guard can be translated on its own because Solidity reads
//! state by name (`balances[from]`). A Solana instruction reads a map entry
//! from an account it was handed, so translating a guard needs the schema:
//! which names are states, which are arguments, and which entry account
//! each index expression is. The translator therefore takes the schema and
//! translates an action's guard in place.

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

    /// The `require!` lines for an action's guard, one per top-level `&&`
    /// clause, as they appear in the generated handler.
    pub fn translate_guard(&self, action_id: &str) -> Result<Vec<String>, String> {
        let a = self
            .plan
            .actions
            .iter()
            .find(|a| a.id == action_id)
            .ok_or_else(|| format!("no action {action_id}"))?;
        Ok(a.clauses
            .iter()
            .map(|c| {
                format!(
                    "require!({}, PflowError::{});",
                    codegen::strip_outer_parens(&codegen::rexpr(&self.plan, a, &c.expr)),
                    c.error
                )
            })
            .collect())
    }

    /// The instruction arguments the action takes (from its arcs and its
    /// guard), as `(schema name, Rust type)`, in signature order.
    pub fn extract_parameters(&self, action_id: &str) -> Result<Vec<(String, String)>, String> {
        let a = self
            .plan
            .actions
            .iter()
            .find(|a| a.id == action_id)
            .ok_or_else(|| format!("no action {action_id}"))?;
        Ok(a.params
            .iter()
            .map(|p| (p.name.clone(), p.ty.rust().to_string()))
            .collect())
    }
}
