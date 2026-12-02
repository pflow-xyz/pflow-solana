//! The generator's own tests: no Solana toolchain needed. `make verify`
//! then compiles every program and holds it to its trace and the vectors.

use std::collections::BTreeMap;

use pflow_solana::examples::{self, Source};
use pflow_solana::plan::{ErrorKind, Plan};
use pflow_solana::{conformance, manifest, parity, workspace};
use pflow_tokenmodel::{standards, Schema};

fn source(name: &str) -> Source {
    examples::by_name(name).unwrap_or_else(|| panic!("no net {name}"))
}

fn plan(name: &str) -> Plan {
    let s = source(name);
    Plan::new(&s.schema, &s.net_id, &s.element_refs).unwrap()
}

/// Every generated file parses as Rust.
#[test]
fn every_net_generates_valid_rust() {
    for s in examples::all() {
        let g = workspace::generate_program(&s).unwrap_or_else(|e| panic!("{}: {e}", s.net_id));
        syn::parse_file(&g.lib_rs).unwrap_or_else(|e| panic!("{} lib.rs: {e}", s.net_id));
        syn::parse_file(&g.rt_rs).unwrap_or_else(|e| panic!("{} rt.rs: {e}", s.net_id));
    }
    syn::parse_file(workspace::HARNESS_LIB).unwrap();
    syn::parse_file(workspace::RECEIVER_LIB).unwrap();
}

/// The canonical list is generated in full, in order, before the local nets.
#[test]
fn every_standard_is_a_program() {
    let all = examples::all();
    let ids: Vec<String> = standards::all().into_iter().map(|s| s.id).collect();
    assert_eq!(ids.len(), 14);
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(&all[i].net_id, id);
        let p = plan(id);
        assert_eq!(
            p.actions.len(),
            all[i].schema.actions.len(),
            "{id}: one instruction per transition"
        );
    }
}

#[test]
fn generation_is_deterministic() {
    for name in ["pflow/ERC20", "pflow/Combined", "coffeeshop"] {
        let a = workspace::generate_program(&source(name)).unwrap();
        let b = workspace::generate_program(&source(name)).unwrap();
        assert_eq!(a.lib_rs, b.lib_rs);
        assert_eq!(a.trace_json, b.trace_json);
        assert_eq!(a.spec_json, b.spec_json);
        assert_eq!(a.conformance_json, b.conformance_json);
    }
}

/// Access control comes from the standard's mixins, with OpenZeppelin's
/// errors; there is no built-in authority.
#[test]
fn acl_is_the_nets_with_oz_errors() {
    let p = plan("pflow/ERC20");
    let mint = p.actions.iter().find(|a| a.id == "mint").unwrap();
    let acc = mint.access.as_ref().unwrap();
    assert_eq!(acc.modifier, "onlyRole");
    assert_eq!(acc.error, "AccessControlUnauthorizedAccount");
    let transfer = p.actions.iter().find(|a| a.id == "transfer").unwrap();
    assert!(transfer.access.is_none());
    assert_eq!(transfer.clauses[0].error, "ERC20InvalidReceiver");
    assert_eq!(transfer.clauses[1].error, "ERC20InsufficientBalance");
    let renounce = p.actions.iter().find(|a| a.id == "renounceRole").unwrap();
    assert_eq!(renounce.clauses[0].error, "AccessControlBadConfirmation");
    assert_eq!(
        p.error_kind("AccessControlUnauthorizedAccount"),
        Some(ErrorKind::Unauthorized)
    );
    let o = plan("pflow/Ownable");
    let t = o
        .actions
        .iter()
        .find(|a| a.id == "transferOwnership")
        .unwrap();
    assert_eq!(
        t.access.as_ref().unwrap().error,
        "OwnableUnauthorizedAccount"
    );
    // The OZ errors and the base errors are in the program; no "Unauthorized".
    let g = workspace::generate_program(&source("pflow/ERC20")).unwrap();
    assert!(g.lib_rs.contains("    AccessControlUnauthorizedAccount,"));
    assert!(!g.lib_rs.contains("    Unauthorized,"));
    assert!(!g.lib_rs.contains("authority"));
    // A local net has no access rule at all: mint is open, as its net says.
    let e = plan("erc20");
    assert!(e.actions.iter().all(|a| a.access.is_none()));
}

/// The ACL places are accounts like any other, and genesis writes them.
#[test]
fn genesis_writes_the_acl() {
    let p = plan("pflow/AccessControlEnumerable");
    assert_eq!(
        p.genesis
            .iter()
            .map(|g| g.name.as_str())
            .collect::<Vec<_>>(),
        ["defaultAdmin"]
    );
    // roles[0][admin] = true, roleMembers[0][1] = admin, roleMemberCount[0] = 1,
    // roleMemberPositions[0][admin] = 1
    assert_eq!(p.init_entries.len(), 4);
    let g = workspace::generate_program(&source("pflow/AccessControlEnumerable")).unwrap();
    assert!(g
        .lib_rs
        .contains("pub fn initialize(ctx: Context<Initialize>, default_admin: Pubkey)"));
}

/// Each declared binding is computed by the program the way the binding
/// contract says.
#[test]
fn bindings_are_computed_on_chain() {
    let g = workspace::generate_program(&source("pflow/ERC2612")).unwrap();
    assert!(g.lib_rs.contains("rt::now()?"));
    assert!(g.lib_rs.contains("let b_signer: Pubkey = rt::permit_signer(&ctx.accounts.instructions, program_id, ctx.accounts.metadata.name.as_bytes(),"));
    let g = workspace::generate_program(&source("pflow/ERC4626")).unwrap();
    assert!(g.lib_rs.contains("rt::max_withdraw("));
    let g = workspace::generate_program(&source("pflow/ERC5725")).unwrap();
    assert!(g.lib_rs.contains("rt::vested("));
    let g = workspace::generate_program(&source("pflow/ERC721")).unwrap();
    assert!(g
        .lib_rs
        .contains("rt::receiver_accepts(&ctx.accounts.receiver_to, &to, true,"));
    let g = workspace::generate_program(&source("pflow/ERC1363")).unwrap();
    assert!(g
        .lib_rs
        .contains("rt::receiver_accepts(&ctx.accounts.receiver_to, &to, false,"));
    let g = workspace::generate_program(&source("pflow/ZKPoll")).unwrap();
    assert!(g.lib_rs.contains("rt::stub_verify(&proof)"));
}

/// Standards v2.1: OZ's error per clause in OZ's order, declared views,
/// ERC-165, conditional events and genesis events.
#[test]
fn standards_v2_1_surface() {
    // Clause errors come from Action.errors, in the guard's order.
    let p = plan("pflow/ERC20");
    let tf = p.actions.iter().find(|a| a.id == "transferFrom").unwrap();
    let errs: Vec<&str> = tf.clauses.iter().map(|c| c.error.as_str()).collect();
    assert_eq!(errs[0], "ERC20InsufficientAllowance");
    assert_eq!(errs[1], "ERC20InvalidApprover");
    // A false guard fails with its first clause that does not hold.
    let g = workspace::generate_program(&source("pflow/ERC20")).unwrap();
    assert!(g
        .lib_rs
        .contains("if g1 == Some(false) || g2 == Some(false)"));
    assert!(g.lib_rs.contains(
        "if g1 != Some(true) { msg!(\"ERC20InvalidReceiver({})\", to); return err!(PflowError::ERC20InvalidReceiver); }"
    ));
    // Views: name, symbol, decimals from a Metadata account.
    assert!(g
        .lib_rs
        .contains("pub fn name<'info>(ctx: Context<'info, NameView<'info>>) -> Result<String>"));
    assert!(g.lib_rs.contains(
        "pub fn decimals<'info>(ctx: Context<'info, DecimalsView<'info>>) -> Result<u8>"
    ));
    assert!(g.lib_rs.contains("pub struct Metadata {"));
    // ERC-165: the declared ids, as a view instruction.
    assert!(g.lib_rs.contains("pub fn supports_interface(_ctx: Context<SupportsInterface>, interface_id: [u8; 4]) -> Result<bool>"));
    assert!(g.lib_rs.contains("[0x01, 0xff, 0xc9, 0xa7]"));
    // Genesis: RoleAdminChanged for MINTER_ROLE.
    assert!(g.lib_rs.contains("emit!(RoleAdminChanged {"));
    let p = plan("pflow/ERC721");
    let uri = p.views.iter().find(|v| v.name == "tokenURI").unwrap();
    assert_eq!(uri.require.as_ref().unwrap().2, "ERC721NonexistentToken");
    let g = workspace::generate_program(&source("pflow/ERC721")).unwrap();
    assert!(g
        .lib_rs
        .contains("rt::concat_id(&ctx.accounts.metadata.base_uri, token_id)"));
    assert!(g.lib_rs.contains("[0x80, 0xac, 0x58, 0xcd]"));
    // EIP-5192: Locked on a locking safeMint.
    let p = plan("pflow/ERC5192");
    let mint = p.actions.iter().find(|a| a.id == "safeMint").unwrap();
    assert_eq!(mint.emits.len(), 1);
    assert_eq!(mint.emits[0].name, "Locked");
    assert!(mint.emits[0].when.is_some());
    // Ownable, ERC-4626 and ZKPoll declare no interfaces; Ownable no views.
    assert!(plan("pflow/Ownable").interfaces.is_empty());
    assert!(plan("pflow/Ownable").views.is_empty());
    assert!(plan("pflow/ERC4626").interfaces.is_empty());
    // AccessControlEnumerable keeps EnumerableSet's positions.
    let p = plan("pflow/AccessControlEnumerable");
    assert!(p.state("roleMemberPositions").is_some());
}

/// Batch arcs take `Vec<u64>` arguments and their entries in
/// remaining_accounts; struct places hold Borsh structs.
#[test]
fn batches_and_structs() {
    let g = workspace::generate_program(&source("pflow/ERC1155")).unwrap();
    assert!(g.lib_rs.contains("ids: Vec<u64>, values: Vec<u64>"));
    assert!(g
        .lib_rs
        .contains("rt::next_account(ctx.remaining_accounts, &mut cursor)?"));
    let g = workspace::generate_program(&source("pflow/ERC5725")).unwrap();
    assert!(g.lib_rs.contains("pub struct VestingSchedule {"));
    assert!(g.lib_rs.contains("pub value: VestingSchedule,"));
}

/// Cleared entries are closed.
#[test]
fn cleared_entries_are_closed() {
    let g = workspace::generate_program(&source("pflow/ERC721")).unwrap();
    assert!(g
        .lib_rs
        .contains("rt::close_if_zero(&ctx.accounts.owners_token_id"));
}

#[test]
fn refusals_name_the_reason() {
    let mut s = Schema::new("bad");
    s.add_data_state("tags", "map[string]bool", None, false);
    let e = Plan::from_schema(&s).unwrap_err();
    assert!(e.contains("type \"string\" has no Solana mapping"), "{e}");

    let mut s = Schema::new("bad");
    s.add_data_state("x", "uint256", None, false);
    s.add_action(pflow_tokenmodel::Action {
        id: "f".into(),
        guard: "x > 0.5".into(),
        ..Default::default()
    });
    let e = Plan::from_schema(&s).unwrap_err();
    assert!(e.contains("fractional literal"), "{e}");

    let mut s = Schema::new("bad");
    s.add_data_state("x", "uint256", None, false);
    s.add_action(pflow_tokenmodel::Action {
        id: "f".into(),
        guard: "maxWithdraw(owner) > 0".into(),
        ..Default::default()
    });
    let e = Plan::from_schema(&s).unwrap_err();
    assert!(
        e.contains("call maxWithdraw(owner) is not translated"),
        "{e}"
    );
}

/// A legacy net's value-less arcs carry `to`, `isApproved`, the weight or
/// `amount`, as pflow-rs's firing rule reads them.
#[test]
fn value_less_arcs_are_normalized() {
    let s = pflow_solana::plan::normalize(&examples::erc721());
    let to_owners: Vec<&str> = s
        .arcs
        .iter()
        .filter(|a| a.target == "owners")
        .map(|a| a.value.as_str())
        .collect();
    assert!(to_owners.iter().all(|v| *v == "to"), "{to_owners:?}");
}

/// Every vector is accounted for, and the canonical nets skip none.
#[test]
fn every_vector_is_accounted_for() {
    let gs: Vec<_> = examples::all()
        .iter()
        .map(|s| workspace::generate_program(s).unwrap())
        .collect();
    let pairs: Vec<(&Plan, &Schema)> = gs.iter().map(|g| (&g.plan, &g.source.schema)).collect();
    let a = conformance::audit(&pairs).unwrap();
    for ((cat, _), names) in &a.skipped {
        for n in names {
            let v = conformance::vectors().unwrap();
            let net = v["firings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["name"] == n.as_str())
                .unwrap()["net"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(!net.starts_with("pflow/"), "{n} ({net}) is skipped ({cat})");
        }
    }
    // Every pflow/* vector reaches a program.
    let runs: usize = gs
        .iter()
        .filter(|g| g.plan.net_id.starts_with("pflow/"))
        .map(|g| g.cases.len())
        .sum();
    let v = conformance::vectors().unwrap();
    let want = v["firings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["net"].as_str().unwrap_or("").starts_with("pflow/"))
        .count();
    assert_eq!(runs, want);
}

/// Conformance v6: every trace and every step of every canonical net reaches
/// a program's `pflow/traces.json`, and its invariants are the file's. The
/// steps that are no call are the zero-caller refusals and the listed
/// receiver-is-the-caller steps, nothing else.
#[test]
fn every_trace_is_replayed() {
    let v = conformance::vectors().unwrap();
    let skips = conformance::skips().unwrap();
    let gs: Vec<_> = examples::all()
        .iter()
        .filter(|s| s.is_standard())
        .map(|s| workspace::generate_program(s).unwrap())
        .collect();
    let (mut traces, mut steps) = (0, 0);
    for g in &gs {
        let doc: serde_json::Value =
            serde_json::from_str(g.traces_json.as_ref().expect("a traces.json")).unwrap();
        traces += g.trace_tally.traces;
        steps += g.trace_tally.steps;
        let n_inv = v["invariants"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["net"] == g.plan.net_id.as_str())
            .count();
        assert_eq!(
            doc["invariants"].as_array().unwrap().len(),
            n_inv,
            "{}",
            g.plan.net_id
        );
        for t in doc["traces"].as_array().unwrap() {
            for (i, s) in t["steps"].as_array().unwrap().iter().enumerate() {
                if s["encodable"] == serde_json::json!(true) {
                    continue;
                }
                let name = format!("{}#{i}", t["name"].as_str().unwrap());
                let class = s["not_a_call"].as_str().unwrap();
                match class {
                    "zero_caller" => {
                        assert_eq!(s["expect"]["valid"], serde_json::json!(false), "{name}")
                    }
                    "callback_receiver_is_caller" => {
                        assert!(
                            skips.iter().any(|k| k.vector == name),
                            "{name} is not listed"
                        )
                    }
                    other => panic!("{name}: no call for {other}"),
                }
            }
        }
    }
    let want_traces = v["traces"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["net"].as_str().unwrap().starts_with("pflow/"))
        .count();
    let want_steps: usize = v["traces"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["net"].as_str().unwrap().starts_with("pflow/"))
        .map(|t| t["steps"].as_array().unwrap().len())
        .sum();
    assert_eq!((traces, steps), (want_traces, want_steps));
}

/// The manifest realizes every element of every standard but the
/// constraints (which the harness traces check, not the program), and is
/// tied to the ontology's standards dump.
#[test]
fn manifest_has_no_gaps() {
    let gs: Vec<_> = examples::all()
        .iter()
        .filter(|s| s.is_standard())
        .map(|s| workspace::generate_program(s).unwrap())
        .collect();
    let refs: Vec<&workspace::Generated> = gs.iter().collect();
    let m = manifest::manifest(&refs).unwrap();
    assert_eq!(m["format"], "pflow-contract-manifest");
    assert_eq!(m["kind"], "realizations");
    assert_eq!(m["backend"], "anchor");
    assert_eq!(m["version"], serde_json::json!(1.2));
    assert_eq!(
        m["standards_sha256"].as_str().unwrap(),
        manifest::standards_sha256()
    );
    // The ontology pins pflow-rs's committed standards.json; this is its sha256 at ed15370 (unchanged since fc8e816).
    assert_eq!(
        manifest::standards_sha256(),
        "eb5baa428df97c3dece4928ef012768b8742faa10134428225cd9d4bb1005cf1"
    );
    let nets = m["nets"].as_array().unwrap();
    assert_eq!(nets.len(), 14);
    for n in nets {
        assert_eq!(n["status"], "generated", "{}", n["net"]);
        for gap in n["gaps"].as_array().unwrap() {
            assert!(
                gap["element"].as_str().unwrap().contains("#constraint:"),
                "{}: gap {gap}",
                n["net"]
            );
        }
    }
    let table = parity::table(&refs);
    assert_eq!(table.lines().count(), 2 + 14);
}

/// The committed manifest and README table are what the generator makes
/// (the `check` command does this too; this keeps `cargo test` honest).
#[test]
fn committed_manifest_is_fresh() {
    let gs: Vec<_> = examples::all()
        .iter()
        .map(|s| workspace::generate_program(s).unwrap())
        .collect();
    let refs: Vec<&workspace::Generated> = gs.iter().collect();
    let want = workspace::pretty_canonical(&manifest::manifest(&refs).unwrap());
    let have = std::fs::read_to_string(manifest::PATH).unwrap();
    assert!(
        want == have,
        "manifests/anchor.json is stale: run make generate"
    );
    let readme = std::fs::read_to_string("README.md").unwrap();
    assert_eq!(
        parity::splice(&readme, &parity::table(&refs)).unwrap(),
        readme
    );
    let _ = BTreeMap::<u8, u8>::new();
}

/// The reflection pass: the receiver hook after the effect, OZ's error
/// arguments logged, the converged `Pflow*` names, the not-a-call classes.
#[test]
fn reflection_uniformity() {
    // E4: the clause that reads the hook's answer is deferred, and the hook
    // is called after the writes and the event.
    let p = plan("pflow/ERC721");
    let st = p
        .actions
        .iter()
        .find(|a| a.id == "safeTransferFrom")
        .unwrap();
    let deferred: Vec<usize> = (0..st.clauses.len())
        .filter(|n| st.clauses[*n].deferred)
        .collect();
    assert_eq!(deferred, [4]);
    let g = workspace::generate_program(&source("pflow/ERC721")).unwrap();
    let body = &g.lib_rs[g.lib_rs.find("pub fn safe_transfer_from<'info>(").unwrap()..];
    let body = &body[..body.find("\n    }\n").unwrap()];
    let emit = body.find("emit!(Transfer {").unwrap();
    let hook = body.rfind("rt::receiver_accepts(").unwrap();
    let check = body
        .rfind("if g5 != Some(true) { msg!(\"ERC721InvalidReceiver({})\", to);")
        .unwrap();
    assert!(emit < hook && hook < check, "the hook follows the effect");
    // E1: OZ's arguments, then the error.
    let g = workspace::generate_program(&source("pflow/ERC20")).unwrap();
    assert!(g.lib_rs.contains(
        "msg!(\"ERC20InsufficientBalance({}, {}, {})\", caller, s_balances_caller, value); return err!(PflowError::ERC20InsufficientBalance);"
    ));
    assert!(g
        .lib_rs
        .contains("msg!(\"AccessControlUnauthorizedAccount({}, {})\", caller, rt::hex("));
    // N7: the converged names; a clause with no OZ error is PflowGuardFalse
    // with its index.
    for n in [
        "PflowInsufficientTokens",
        "PflowInhibited",
        "PflowCapacityExceeded",
        "PflowUnderflow",
        "PflowOverflow",
        "PflowGuardError",
        "PflowGuardFalse",
        "WrongAccount",
        "StringTooLong",
    ] {
        assert!(g.lib_rs.contains(&format!("    {n},")), "{n}");
    }
    assert!(!g.lib_rs.contains("    NotEnabled,"));
    let g = workspace::generate_program(&source("coffeeshop")).unwrap();
    assert!(g.lib_rs.contains("PflowError::PflowInhibited"));
    assert!(g
        .lib_rs
        .contains("msg!(\"PflowGuardFalse({})\", 1); return err!(PflowError::PflowGuardFalse);"));
    assert!(!g.lib_rs.contains("Guard1"));
    // B9: a zero caller is not a call, by the vector's own class.
    let v = conformance::vectors().unwrap();
    let f = v["firings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "ERC1155/burn/guard_false-ERC1155InvalidSender")
        .unwrap();
    assert_eq!(
        conformance::not_a_call_class(f).as_deref(),
        Some("zero_caller")
    );
}
