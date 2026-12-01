//! The generator, without a Solana toolchain: plans, guard translation,
//! refusals, the reference machine and determinism.

use std::collections::BTreeMap;

use pflow_solana::examples;
use pflow_solana::harness::Machine;
use pflow_solana::plan::Plan;
use pflow_solana::types::Ty;
use pflow_solana::GuardTranslator;
use pflow_tokenmodel::{Action, Schema};

fn args(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn param_types(plan: &Plan, action: &str) -> Vec<(String, Ty)> {
    let a = plan.actions.iter().find(|a| a.id == action).unwrap();
    a.params.iter().map(|p| (p.name.clone(), p.ty)).collect()
}

#[test]
fn erc20_signatures_follow_the_solidity_order() {
    let plan = Plan::from_schema(&examples::erc20()).unwrap();
    assert_eq!(
        param_types(&plan, "transfer"),
        vec![
            ("from".into(), Ty::Pubkey),
            ("to".into(), Ty::Pubkey),
            ("amount".into(), Ty::U64)
        ]
    );
    // `caller` is the signer, never an argument.
    assert_eq!(
        param_types(&plan, "transferFrom"),
        vec![
            ("from".into(), Ty::Pubkey),
            ("to".into(), Ty::Pubkey),
            ("amount".into(), Ty::U64)
        ]
    );
    assert!(
        plan.actions
            .iter()
            .find(|a| a.id == "mint")
            .unwrap()
            .privileged
    );
}

#[test]
fn erc721_types_come_from_the_maps() {
    let plan = Plan::from_schema(&examples::erc721()).unwrap();
    // tokenId keys map[uint256]address, so it is a u64; the address-valued
    // output arc defaults to `to`, the bool one to `isApproved`.
    assert_eq!(
        param_types(&plan, "approve"),
        vec![("to".into(), Ty::Pubkey), ("tokenId".into(), Ty::U64)]
    );
    assert_eq!(
        param_types(&plan, "setApprovalForAll"),
        vec![
            ("owner".into(), Ty::Pubkey),
            ("operator".into(), Ty::Pubkey),
            ("isApproved".into(), Ty::Bool)
        ]
    );
}

#[test]
fn guards_translate_clause_by_clause() {
    let t = GuardTranslator::new(&examples::erc20()).unwrap();
    assert_eq!(
        t.translate_guard("transfer").unwrap(),
        vec![
            "require!((s_balances_from as i128) >= (amount as i128), PflowError::TransferGuard0);",
            "require!(to != Pubkey::default(), PflowError::TransferGuard1);",
        ]
    );
    let t = GuardTranslator::new(&examples::erc721()).unwrap();
    // A nested key: operators[owners[tokenId]][caller] is its own entry,
    // whose PDA is derived from the owners entry's value.
    assert_eq!(
        t.translate_guard("approve").unwrap(),
        vec!["require!((s_owners_token_id == caller) || s_operators_owners_token_id_caller, PflowError::ApproveGuard0);"]
    );
}

fn one_action(guard: &str) -> Schema {
    let mut s = Schema::new("t");
    s.add_data_state("balances", "map[address]uint256", None, true);
    s.add_action(Action {
        id: "go".into(),
        guard: guard.into(),
        event_id: String::new(),
        event_bindings: None,
    });
    s
}

#[test]
fn untranslatable_guards_are_refused() {
    for (guard, why) in [
        ("balances[from] / 2 >= amount", "divides as float64"),
        ("balances[from] >= 1.5", "fractional"),
        ("balances >= 1", "without a key"),
        ("balances[from] == from", "used as both Pubkey and u64"),
    ] {
        let err = Plan::from_schema(&one_action(guard)).unwrap_err();
        assert!(err.contains(why), "{guard}: {err}");
    }
}

#[test]
fn an_argument_may_not_shadow_a_state() {
    let err = Plan::from_schema(&one_action("balances[balances] >= 1")).unwrap_err();
    assert!(
        err.contains("map state balances used without a key") || err.contains("name of a state"),
        "{err}"
    );
}

#[test]
fn machine_fires_erc20_like_the_contract() {
    let schema = examples::erc20();
    let plan = Plan::from_schema(&schema).unwrap();
    let ai = |id: &str| plan.actions.iter().position(|a| a.id == id).unwrap();
    let mut m = Machine::new(&plan, &schema, "k0");

    // Only the authority mints.
    assert_eq!(
        m.fire(ai("mint"), &args(&[("to", "k1"), ("amount", "10")]), "k1"),
        Err("Unauthorized".into())
    );
    m.fire(ai("mint"), &args(&[("to", "k1"), ("amount", "10")]), "k0")
        .unwrap();
    // A refused call changes nothing.
    assert_eq!(
        m.fire(
            ai("transfer"),
            &args(&[("from", "k1"), ("to", "k2"), ("amount", "11")]),
            "k1"
        ),
        Err("TransferGuard0".into())
    );
    // from == to: the same entry named twice ends where it started.
    m.fire(
        ai("transfer"),
        &args(&[("from", "k1"), ("to", "k1"), ("amount", "4")]),
        "k1",
    )
    .unwrap();
    let dump = m.dump();
    assert_eq!(dump["balances"]["k1"], 10);
    assert_eq!(dump["totalSupply"], 10);
    m.fire(
        ai("transfer"),
        &args(&[("from", "k1"), ("to", "k2"), ("amount", "4")]),
        "k1",
    )
    .unwrap();
    assert_eq!(m.dump()["balances"]["k2"], 4);
    assert_eq!(m.world.seq, 3);
}

#[test]
fn machine_uses_the_firing_rule_for_token_states() {
    let schema = examples::coffeeshop();
    let plan = Plan::from_schema(&schema).unwrap();
    let ai = |id: &str| plan.actions.iter().position(|a| a.id == id).unwrap();
    let mut m = Machine::new(&plan, &schema, "k0");
    let none = args(&[]);
    m.fire(ai("brew"), &none, "k1").unwrap(); // beans 10 -> 8, cups 1
                                              // The inhibitor: no closing with a cup waiting.
    assert_eq!(m.fire(ai("close"), &none, "k1"), Err("NotEnabled".into()));
    m.fire(ai("serve"), &args(&[("to", "k2"), ("price", "3")]), "k1")
        .unwrap();
    m.fire(ai("close"), &none, "k1").unwrap();
    // The read arc on `open`: no brewing while closed, and nothing consumed.
    assert_eq!(m.fire(ai("brew"), &none, "k1"), Err("NotEnabled".into()));
    let d = m.dump();
    assert_eq!(
        (d["beans"].clone(), d["cups"].clone(), d["closed"].clone()),
        (8.into(), 0.into(), 1.into())
    );
    assert_eq!(d["served"]["k2"], 1);
    assert_eq!(d["revenue"], 3);
}

#[test]
fn generation_is_deterministic() {
    for schema in examples::all() {
        let a = pflow_solana::generate(&schema).unwrap();
        let b = pflow_solana::generate(&schema).unwrap();
        assert_eq!(a.lib_rs, b.lib_rs, "{}", schema.name);
        assert_eq!(a.trace_json, b.trace_json, "{}", schema.name);
        assert_eq!(a.parity_rs, b.parity_rs, "{}", schema.name);
    }
}

#[test]
fn every_action_is_both_accepted_and_refused_in_its_trace() {
    for schema in examples::all() {
        let g = pflow_solana::generate(&schema).unwrap();
        for a in &g.plan.actions {
            assert!(
                g.coverage.ok.get(&a.id).copied().unwrap_or(0) > 0,
                "{}: {} is never accepted",
                schema.name,
                a.id
            );
            let refusable = a.privileged || !a.clauses.is_empty() || !a.checks.is_empty();
            if refusable {
                assert!(
                    g.coverage.refused.contains_key(&a.id),
                    "{}: {} is never refused",
                    schema.name,
                    a.id
                );
            }
        }
    }
}

#[test]
fn constraint_checker_catches_what_the_net_allows() {
    use pflow_solana::constraints::Constraint;
    // ERC-721's balances move by the `amount` argument (its arcs carry no
    // weight), so a mint of amount 0 gives a token an owner with balance 0.
    let schema = examples::erc721();
    let plan = Plan::from_schema(&schema).unwrap();
    let ai = |id: &str| plan.actions.iter().position(|a| a.id == id).unwrap();
    let c = Constraint::parse(
        "ownership",
        "forall t: owners[t] != address(0) => balances[owners[t]] >= 1",
    )
    .unwrap();
    let mut m = Machine::new(&plan, &schema, "k0");
    assert!(c.holds(&m).unwrap());
    m.fire(
        ai("mint"),
        &args(&[("to", "k1"), ("tokenId", "1"), ("amount", "1")]),
        "k0",
    )
    .unwrap();
    assert!(c.holds(&m).unwrap());
    m.fire(
        ai("mint"),
        &args(&[("to", "k2"), ("tokenId", "2"), ("amount", "0")]),
        "k0",
    )
    .unwrap();
    assert!(!c.holds(&m).unwrap(), "owner k2 of token 2 has balance 0");

    let schema = examples::erc20();
    let plan = Plan::from_schema(&schema).unwrap();
    let mut m = Machine::new(&plan, &schema, "k0");
    let c = Constraint::parse("conservation", "sum(balances) == totalSupply").unwrap();
    let mint = plan.actions.iter().position(|a| a.id == "mint").unwrap();
    m.fire(mint, &args(&[("to", "k1"), ("amount", "7")]), "k0")
        .unwrap();
    assert!(c.holds(&m).unwrap());
    m.world.marking.insert(
        plan.state("totalSupply").unwrap(),
        pflow_solana::harness::V::U(8),
    );
    assert!(!c.holds(&m).unwrap());
}

#[test]
fn every_generated_file_is_valid_rust() {
    for schema in examples::all() {
        let g = pflow_solana::generate(&schema).unwrap();
        for (what, src) in [
            ("lib.rs", &g.lib_rs),
            ("rt.rs", &g.rt_rs),
            ("parity.rs", &g.parity_rs),
        ] {
            if let Err(e) = syn::parse_file(src) {
                panic!("{}: generated {what} does not parse: {e}", schema.name);
            }
        }
    }
}

#[test]
fn a_literal_arc_value_is_a_constant_amount() {
    // bitwrap's ERC-721 moves balances by `value: "1"`, not by an argument.
    let plan = Plan::from_schema(&examples::bitwrap_erc721()).unwrap();
    for (name, _) in param_types(&plan, "transferFrom") {
        assert_ne!(name, "1");
    }
    assert!(!param_types(&plan, "transferFrom")
        .iter()
        .any(|(n, _)| n == "amount"));
}

// ---- pflow-cel's conformance vectors ----

use pflow_solana::conformance::{self, Category};

#[test]
fn conformance_vectors_are_pinned_by_sha256() {
    assert_eq!(
        conformance::sha256_hex(conformance::VECTORS.as_bytes()),
        conformance::VECTORS_SHA256,
        "testdata/conformance.json drifted from its pin"
    );
    conformance::vectors().unwrap();
    conformance::skips().unwrap();
}

/// The vendored copy is byte for byte the one in pflow-rs at the rev
/// `Cargo.toml` pins (found through cargo's checkout of that rev).
#[test]
fn conformance_vectors_are_pflow_rs_at_the_pinned_rev() {
    let out = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata");
    assert!(out.status.success(), "cargo metadata failed");
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let tokenmodel = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "pflow-tokenmodel")
        .expect("pflow-tokenmodel in the dependency graph");
    let manifest = std::path::PathBuf::from(tokenmodel["manifest_path"].as_str().unwrap());
    let theirs = manifest
        .parent()
        .unwrap()
        .join("../pflow-cel/testdata/conformance.json");
    let theirs = std::fs::read(&theirs).unwrap_or_else(|e| panic!("{}: {e}", theirs.display()));
    assert_eq!(
        conformance::sha256_hex(&theirs),
        conformance::VECTORS_SHA256,
        "pflow-rs at the pinned rev has different vectors: copy them to testdata/ and review"
    );
}

/// Every vector is run by the program generated from its net, or listed in
/// testdata/conformance-skips.json with a reason; every listed net is still
/// refused, with the refusal the list names.
#[test]
fn every_conformance_vector_is_run_or_skipped() {
    let audit = conformance::audit().unwrap_or_else(|e| panic!("{e}"));
    let v = conformance::vectors().unwrap();
    let total = v["firings"].as_array().unwrap().len();
    let run: usize = audit.run.values().map(Vec::len).sum();
    let skipped: usize = audit.skipped.values().map(Vec::len).sum();
    assert_eq!(run + skipped, total);
    // The nets this backend runs today.
    let programs: Vec<&str> = audit.run.keys().map(String::as_str).collect();
    assert_eq!(
        programs,
        vec!["bitwrap_erc721", "erc1155", "erc20", "erc721", "gate"]
    );
    // Each program's generated case file holds exactly its vectors.
    for schema in examples::all() {
        let g = pflow_solana::generate(&schema).unwrap();
        let want = audit.run.get(&schema.name).cloned().unwrap_or_default();
        let got: Vec<String> = g
            .conformance_json
            .map(|c| {
                let c: serde_json::Value = serde_json::from_str(&c).unwrap();
                c["cases"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c["name"].as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(got, want, "{}", schema.name);
    }
    // Only disagreements are listed for nets a program runs.
    for s in conformance::skips().unwrap() {
        if audit.run.values().flatten().any(|n| *n == s.vector) {
            assert_eq!(s.category, Category::Disagreement, "{}", s.vector);
        }
    }
}

#[test]
fn a_vector_that_cannot_be_called_is_said_so() {
    let g = pflow_solana::generate(&examples::erc20()).unwrap();
    let c: serde_json::Value = serde_json::from_str(&g.conformance_json.unwrap()).unwrap();
    let case = |name: &str| -> serde_json::Value {
        c["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(
        case("erc20-transfer-negative-amount")["encode_error"],
        "amount: -5 is not a u64"
    );
    assert_eq!(
        case("erc20-unknown-transition")["encode_error"],
        "the program has no instruction `transfr`"
    );
    assert_eq!(
        case("erc20-transfer-shadowing")["encode_error"],
        "binding balances: `transfer` takes no such argument"
    );
    // A tampered output still runs: the program's own output decides.
    let t = case("erc20-transfer-tampered-recipient");
    assert!(t["encode_error"].is_null());
    assert_eq!(
        t["state_out"]["balances"]["0x00000000000000000000000000000000000000b0"],
        66
    );
    // An output naming a place the program does not have cannot be equalled.
    assert_eq!(
        case("erc20-unknown-place-out")["out_error"],
        "marking_out: fees: the program has no such place"
    );
}
