# pflow-solana

Solana programs from pflow token models: a Petri net goes in, and an
[Anchor](https://www.anchor-lang.com) program comes out, together with the
tests that check the program behaves like the net. It is the Solana
counterpart of
[pflow-solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity)
and [pflow-cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm), and it
generates from the same schemas. The programs are also held to
[pflow-cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel)'s
conformance vectors (see [Conformance with pflow-cel](#conformance-with-pflow-cel)).

The pipeline is the same on every chain:

1. describe a contract,
2. model it as a token model, a Petri net whose places hold the state,
3. simulate it and fire it interactively in pflow,
4. generate the on-chain code,
5. test the code against the net,
6. deploy (here, localnet only).

The net stays the source of truth. The generated program is a function of
it, and so are the generated tests: every program ships with a trace,
recorded by firing its net in pflow, which the program has to reproduce
step by step.

```sh
make verify   # generator tests, freshness, anchor build, parity, conformance, mutants
```

## What `make verify` checks

| Step | What it proves |
|---|---|
| `cargo test` | The generator: planning, guard translation, OZ errors per clause, views, ERC-165, refusals, determinism, and that the committed manifest and README table are fresh. |
| `pflow-solana check` | `anchor/` (and `manifests/anchor.json`, and the table below) is exactly what the nets generate today. A hand edit or a stale generation fails. |
| `pflow-solana coverage` | Every conformance vector is run by the program generated from its net, is not a call, or is listed with a reason in [`testdata/conformance-skips.json`](testdata/conformance-skips.json). |
| `anchor build` | Every generated program and its IDL compile with the pinned toolchain. |
| trace | Each program, in [LiteSVM](https://github.com/LiteSVM/litesvm), replays its net's trace from `initialize`: the genesis events, then at every step the same verdict and error, the same events (the declared one and any conditional ones), and every account exactly as the net's marking says (no entry missing, none extra, no zero entry left open). Then every declared view and `supports_interface` over the last marking. |
| conformance | Each program against pflow-cel's vectors for its net (v3): the vector's input marking is written into fresh accounts, the call is made with its bindings, and the outcome must be the generator's prediction exactly, down to OpenZeppelin's error name. |
| mutants | Six programs are deliberately broken (a guard off by one, an arc assigning the wrong value, a clause dropped, an inhibitor misread, a conditional event emitted always, a view's requirement dropped). Each one's test has to fail. |

All of it is one harness ([`anchor/harness`](anchor/harness/src/lib.rs)), the
same for every program: it knows no net, and reads each program's
`pflow/spec.json` (its interface), `pflow/trace.json` (the net's reference
trace, fired by `pflow_tokenmodel::firing`) and `pflow/conformance.json`
(its vectors, with the predicted outcome of each).

### Toolchain

Pinned in [`toolchain.env`](toolchain.env). Install it into `$HOME` (nothing
system-wide) with `make toolchain`:

| | version |
|---|---|
| Anchor CLI and `anchor-lang` | 1.2.2 |
| Solana (Agave) CLI | 4.1.2 |
| platform-tools | v1.57 (passed to `anchor build --tools-version`) |
| Rust, generator | 1.99.1 (`rust-toolchain.toml`) |
| Rust, programs and tests | 1.89.0 (`anchor/rust-toolchain.toml`) |
| LiteSVM | 0.15 (locked in `anchor/Cargo.lock`) |
| pflow-rs | `80a055f` (standards v2.1, conformance v3) |

`make verify` passes on Linux x86_64. A cold `anchor build` of the 22
programs takes about 15 minutes.

**Localnet only.** Nothing here deploys to, or talks to, any cluster. The
program ids are derived from keypairs anyone can recompute (see below),
the programs are unaudited, and they do exactly what their nets say,
including whatever the nets leave unguarded.

## The canonical standards

`pflow_tokenmodel::standards::all()` is the list every backend generates
from: 14 nets, `pflow/Ownable` to `pflow/Combined`, with OpenZeppelin's (or
the EIP's) behaviour. Each becomes a program `pflow_<name>` in
[`anchor/programs/`](anchor/programs), beside eight local nets (go-pflow's
and bitwrap's ERC nets, `coffeeshop`, pflow-cel's `gate`).

| Net | Program |
|---|---|
| token place | a `u64` on the `Marking` account (PDA `["marking"]`); a capacity is enforced (`CapacityExceeded`) |
| scalar data place | a field on `Marking` |
| map place `map[K1]..map[Kn]V` | one PDA per entry, seeds `[place, k1, .., kn]`, holding `{Place}Entry { value }`. An absent entry reads as zero. It is created (rent from the caller) when a non-zero value is stored, and **closed** (rent back to the caller) when a firing leaves it zero, so the accounts are exactly the non-zero entries of the marking |
| struct type (`VestingSchedule`) | a Borsh struct, every field zero by default, so a missing key reads as its zero |
| `owner`, `roles`, `roleAdmin`, `roleMembers`, `roleMemberCount`, `roleMemberPositions` | ordinary places, so PDAs like any other: the ACL is the net's, and there is **no built-in authority** |
| `onlyOwner`, `onlyRole(R)` | checked before the guard, failing with `OwnableUnauthorizedAccount` / `AccessControlUnauthorizedAccount` |
| genesis parameters (`defaultAdmin`, `name`, `baseURI`, ...) | `initialize`'s arguments: it writes the initial marking, the `Metadata` account (PDA `["metadata"]`, the strings the views return, at most 128 bytes each) and emits the genesis events (`RoleAdminChanged`) |
| transition | one instruction: argument bounds, enablement and capacity, access, the declared bindings, the guard, the effect (inputs then outputs, in arc order), the events |
| guard | one check per top-level `&&` clause, evaluated as CEL evaluates it (int64, `error && false` is `false`). A false guard fails with the error of its **first clause that does not hold**, in OpenZeppelin's check order (`firing::failing_clause`): OZ's custom error where the net maps one (`ERC20InsufficientAllowance`, `ERC721IncorrectOwner`, ...), `{Action}Guard{n}` otherwise |
| batch arc (`ids`, `values`) | `Vec<u64>` arguments, entries in `remaining_accounts`; arrays of different lengths are `MalformedBindings` |
| value-less arc | `to` into an address map, `isApproved` into a bool map |
| declared event | `#[event]` with the standard's name and fields; `Action.emits` (EIP-5192 `Locked` on a locking `safeMint`) after it, when its condition holds |
| declared view (`name`, `symbol`, `decimals`, `tokenURI`, `uri`) | a view instruction that returns its value as return data; `tokenURI` of a missing token fails with `ERC721NonexistentToken` |
| ERC-165 interfaces | `supports_interface(interface_id: [u8; 4]) -> bool` (below) |
| an unknown or extra binding | refused at generation |

Every OZ error name is an Anchor error code of its own (`6000 +` its index in
`PflowError`, listed in each `spec.json`), so a vector's `expect.error` is
checked by name. The error's arguments are not encoded: an Anchor error
carries only its code.

### Declared bindings, by source

| source | binding | on Solana |
|---|---|---|
| clock | `now` | the Clock sysvar's `unix_timestamp` |
| view | `maxWithdraw`, `maxRedeem` (ERC-4626), `vestedAmount` (ERC-5725) | computed in the instruction from the program's own accounts (`rt::max_withdraw`, `rt::vested`), as `standards::reference` does |
| signature | `signer` (ERC-2612 `permit`) | the key whose signature over the permit digest the **ed25519 program** verified in the instruction just before this one, read through the instructions sysvar; `Pubkey::default()` (address(0)) without one. See the judgment calls |
| callback | `receiverAccepted`, `spenderAccepted` | a CPI to the receiver program (`on_received(selector, payload)`), which accepts by returning the selector as return data. A plain account accepts for ERC-721/1155 and refuses for ERC-1363, as an EOA does |
| verifier | `proofValid` (ZKPoll) | **a stub**: a proof is valid iff it is the single byte `1`. A deployment replaces `rt::stub_verify` with a Groth16 verifier (the alt_bn128 syscalls); the net only needs the verdict |

### ERC-165 on Solana

Solana has no ERC-165 and no ABI selectors. Each program whose net declares
interfaces (`Schema.interfaces`) has a view instruction
`supports_interface(interface_id: [u8; 4]) -> bool` that answers the EVM
question for the EVM ids: true for each declared id (IERC165 `0x01ffc9a7`
included), false for anything else, `0xffffffff` in particular, as EIP-165
requires. The ids name the standard's interface, not the program's Anchor
instructions, so a client written against the standard can ask a program
which standards it implements. Ownable, ERC-4626 and ZKPoll declare none,
as OZ's do not, and have no such instruction.

### Judgment calls

- **ERC-2612 signs with ed25519, not secp256k1.** On Solana the owner is an
  ed25519 key (a `Pubkey`); there is no secp256k1 key or Ethereum address
  bound to it. The permit digest is EIP-712's (domain name = the token's
  `name`, version `"1"`, with the program id in place of chain id and
  contract) over `Permit(owner, spender, value, nonces[owner], deadline)`,
  and the owner signs it with the key the transaction would sign with. The
  binding is still the recovered signer: whoever signed it is `signer`, and
  the guard's `signer == owner` fails with `ERC2612InvalidSigner`.
- **Arguments the net pins stay arguments.** AccessControlEnumerable's
  `index`, `count`, `shift`, `moved` and ERC-20's `current` are instruction
  arguments the guard checks, not values the program derives, as there is
  no ABI on Solana to keep OZ's signatures for. A wrong one is refused.
- **The receiver hook runs before the effect.** The callback binding is
  computed with the other bindings, before the guard; OZ calls the hook
  after the state change. A refusal still names the net's error (the first
  clause that does not hold, in the order the net writes them, which is
  OZ's), and a refused call changes nothing either way; what differs is
  only that the receiver sees the state before the transfer.
- **A vector is not a call** when it lacks a declared binding the program
  computes itself (32, as pflow-solidity reports them) or has the zero
  address as its caller (16): `Pubkey::default()` has no private key, so no
  transaction can be signed as it. Both are `not_a_contract_call`.

## Conformance with pflow-cel

[pflow-cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel)'s
vectors (`crates/pflow-cel/testdata/conformance.json`, version 3) are
vendored in [`testdata/conformance.json`](testdata/conformance.json) and
pinned by sha256 (`fc1d22bc…`). Each vector of a program's net becomes a
case in its `pflow/conformance.json`: its bindings *realized* as the chain
sees them (a view the program computes, a signature the test can make, a
receiver the test can deploy), the outcome `pflow_tokenmodel::firing`
predicts for that call, down to the error name, and whether that agrees with
the vector, including `expect.error`. The harness requires the program to
reach the prediction exactly. So a case that agrees is a vector the program
passes, and one that does not is a disagreement, listed with its reason.

Of the 411 vectors on the 14 standards: **363 run, 360 agree, 3 known
disagreements, 48 not a call, 0 skipped.** The 74 on the local nets: 37 run
and agree, 9 not a call, 28 skipped because the net is refused (pflow-cel's
`Shop` has `map[string]bool`; bitwrap's older ZKPoll, ERC-4626 and ERC-5725).

The three known disagreements, in [`testdata/conformance-skips.json`](testdata/conformance-skips.json),
are one finding: the receiver hook's receiver is the caller
(`ERC1363/approveAndCall/valid`, `ERC4907/safeMint/receiverAccepted-false`,
`Combined/vestSafeTransferFrom/receiverAccepted-false`). On Solana a
receiver that answers the hook is a program, and a program cannot sign the
transaction, so the signer is never one: the program answers as an EOA
does, and the vector's answer cannot be produced on chain.

A listed disagreement that starts agreeing fails generation, as does a
vector that is neither run nor listed.

## The ontology manifest

[`manifests/anchor.json`](manifests/anchor.json) is this backend's
realizations manifest (`pflow-contract-manifest` 1.2, stackdump/ontology-pflow-xyz
`docs/contract-manifest.md`): for every element of every standard, what the
program realizes it with (`anchor.account`, `anchor.instruction`,
`anchor.require` with the generated check, `anchor.event`, `anchor.error`,
`anchor.test`), the clause ACL rules (`acl:<t>/<n>`), the views and
interfaces (`anchor.view`), every arc as its instruction's account update
(`anchor.statement`) and every role as the id bytes the program writes
(`anchor.constant`); the constraints, which the harness checks along each
trace and the programs do not, as gaps; and every vector's result (`agree`,
`known_disagreement`, `not_a_contract_call`) with the program's verdict. It
names the sha256 of the ontology's standards dump (pflow-rs
`crates/pflow-contract-manifest/manifests/standards.json` at the rev
`Cargo.toml` pins). `make check` regenerates it and fails on any difference.

## Program ids

Program `name`'s keypair is the ed25519 key whose seed is
`sha256("pflow-solana localnet program id v1: " + name)`. Generation is
then a pure function of the net, `check` can diff it, and `make keys`
writes the keypairs where `anchor build` expects them. Since anyone can
derive these keys, the programs are for localnet only.

## What the local nets leave open

The programs are faithful, so they inherit their nets' choices. go-pflow's
and bitwrap's ERC-20 `transfer` and `burn` take `from` as an argument and do
not check it against `caller`; `approve` adds to an allowance; go-pflow's
ERC-721 `mint` with `amount = 0` breaks the net's own `ownership`
constraint (the coverage report shows it). The canonical standards close
all of these.

## Not done yet

- Constraints are checked on the reference trace, not on chain.
- An `anchor test` run against `solana-test-validator` or Surfpool: the
  tests use LiteSVM, which runs the same SBF programs in-process.
- A TypeScript client. The IDLs are in `anchor/target/idl/` after a build.
- A real verifier for ZKPoll (the binding is a documented stub).

## Layout

```text
src/plan.rs        schema -> what each instruction must do (types, PDAs, ACL, bindings, clauses, events, views)
src/codegen.rs     plan -> Anchor program (and rt.rs, its helpers)
src/trace.rs       the reference: pflow_tokenmodel::firing walked from genesis; bindings realized; expected errors, events, views
src/spec.rs        plan -> spec.json, the program's interface for the harness
src/conformance.rs pflow-cel's vectors: the pin, the cases, the accounting
src/manifest.rs    the ontology realizations manifest
src/parity.rs      the table below
src/examples.rs    the nets: standards::all(), then the local nets
templates/         the LiteSVM harness and the mock receiver, copied into anchor/
testdata/          conformance.json (vendored, sha256-pinned) and conformance-skips.json
anchor/            the generated Anchor workspace (committed; `make check` keeps it honest)
scripts/           install-toolchain.sh, verify.sh, mutants.sh
```

## License

MIT. Depends on [pflow-rs](https://github.com/pflow-xyz/pflow-rs) (MIT) by
git rev. The ERC nets are go-pflow's (MIT, pflow.xyz) and bitwrap-io's (MIT,
Stackdump.com LLC), as ported into `pflow_tokenmodel::erc`.

## Parity with the other backends

<!-- parity:begin (generated by `make generate`; do not edit) -->

| # | standard | solidity | anchor (this repo) | cosmwasm | cel |
|---|---|---|---|---|---|
| 1 | `pflow/Ownable` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 2/2 transitions, 9/9 vectors agree, 1 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 2 | `pflow/AccessControl` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 3/3 transitions, 10/10 vectors agree | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 3 | `pflow/AccessControlEnumerable` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 3/3 transitions, 10/10 vectors agree | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 4 | `pflow/ERC20` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 8/8 transitions, 25/25 vectors agree | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 5 | `pflow/ERC721` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 9/9 transitions, 26/26 vectors agree, 3 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 6 | `pflow/ERC1155` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 10/10 transitions, 30/30 vectors agree, 5 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 7 | `pflow/ERC2612` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 9/9 transitions, 26/26 vectors agree, 2 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 8 | `pflow/ERC1363` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 11/11 transitions, 29/30 vectors agree, 1 known disagreement, 3 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 9 | `pflow/ERC4626` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 11/11 transitions, 32/32 vectors agree, 3 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 10 | `pflow/ERC4907` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 10/10 transitions, 25/26 vectors agree, 1 known disagreement, 3 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 11 | `pflow/ERC5192` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 9/9 transitions, 25/25 vectors agree, 3 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 12 | `pflow/ERC5725` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 11/11 transitions, 27/27 vectors agree, 6 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 13 | `pflow/ZKPoll` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 6/6 transitions, 20/20 vectors agree, 6 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 14 | `pflow/Combined` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 31/31 transitions, 66/67 vectors agree, 1 known disagreement, 13 not a call | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |

<!-- parity:end -->
