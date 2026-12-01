//! # pflow-solana
//!
//! Anchor (Solana) code generation from pflow token models: the Solana
//! counterpart of pflow-solidity, held to the same canonical standards
//! (`pflow_tokenmodel::standards::all()`) and the same conformance vectors.
//!
//! The pipeline is the same on every chain: describe a contract, model it
//! as a Petri-net token model, simulate it in pflow, then generate the
//! on-chain code and check the code against the net. The net stays the
//! source of truth, and this crate generates the check along with the code.
//!
//! - [`plan`] resolves a `pflow_tokenmodel::Schema` into what each
//!   instruction must do,
//! - [`codegen`] prints the plan as an Anchor program,
//! - [`trace`] fires the net with `pflow_tokenmodel::firing` and records
//!   the trace the program must reproduce,
//! - [`conformance`] turns pflow-cel's conformance vectors into the
//!   program's cases,
//! - [`spec`] describes the program for the shared LiteSVM harness,
//! - [`manifest`] writes the ontology's realizations manifest,
//! - [`workspace`] writes it all as an Anchor workspace.
//!
//! ```no_run
//! let source = pflow_solana::examples::by_name("pflow/ERC20").unwrap();
//! let program = pflow_solana::generate(&source).unwrap();
//! println!("{}", program.lib_rs);
//! ```

pub mod codegen;
pub mod conformance;
pub mod examples;
pub mod expr;
pub mod guardgen;
pub mod manifest;
pub mod parity;
pub mod plan;
pub mod spec;
pub mod trace;
pub mod types;
pub mod workspace;

pub use guardgen::GuardTranslator;
pub use plan::Plan;
pub use workspace::Generated;

/// Generates the Anchor program for a net, with its spec, trace and
/// conformance cases: the counterpart of `pflow_solidity::generate`.
pub fn generate(source: &examples::Source) -> Result<Generated, String> {
    workspace::generate_program(source)
}
