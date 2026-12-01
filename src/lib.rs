//! # pflow-solana
//!
//! Anchor (Solana) code generation from pflow token models: the Solana
//! counterpart of pflow-solidity.
//!
//! The pipeline is the same on both chains: describe a contract, model it
//! as a Petri-net token model, simulate it in pflow, then generate the
//! on-chain code and check the code against the net. The net stays the
//! source of truth, and this crate generates the check along with the code.
//!
//! - [`plan`] resolves a `pflow_tokenmodel::Schema` into what each
//!   instruction must do,
//! - [`codegen`] prints the plan as an Anchor program,
//! - [`harness`] fires the same plan in pflow ([`harness::Machine`]) and
//!   records a trace,
//! - [`testgen`] prints the LiteSVM test that replays that trace against
//!   the compiled program, and holds the program to pflow-cel's
//!   conformance vectors ([`conformance`]),
//! - [`workspace`] writes it all as an Anchor workspace.
//!
//! ```no_run
//! let schema = pflow_solana::examples::erc20();
//! let program = pflow_solana::generate(&schema).unwrap();
//! println!("{}", program.lib_rs);
//! ```

pub mod codegen;
pub mod conformance;
pub mod constraints;
pub mod examples;
pub mod expr;
pub mod guardgen;
pub mod harness;
pub mod plan;
pub mod testgen;
pub mod types;
pub mod workspace;

pub use guardgen::GuardTranslator;
pub use plan::Plan;
pub use workspace::Generated;

/// Generates the Anchor program for a schema, with its parity test and
/// trace: the counterpart of `pflow_solidity::generate`.
pub fn generate(schema: &pflow_tokenmodel::Schema) -> Result<Generated, String> {
    workspace::generate_program(schema)
}
