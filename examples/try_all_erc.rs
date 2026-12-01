//! Which of pflow-tokenmodel's ERC schemas this backend can generate.
//! `cargo run --example try_all_erc`
fn main() {
    for (origin, name, schema) in pflow_tokenmodel::erc::all() {
        match pflow_solana::generate(&schema) {
            Ok(g) => {
                let ok: usize = g.coverage.ok.values().sum();
                println!(
                    "{origin:<10} {name:<16} generates ({} actions, {ok} accepted steps)",
                    g.plan.actions.len()
                );
            }
            Err(e) => println!("{origin:<10} {name:<16} REFUSED: {e}"),
        }
    }
}
