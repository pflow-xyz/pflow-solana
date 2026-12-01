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
| `cargo test` | The generator: guard translation, type inference, refusals, the reference machine, determinism. |
| `pflow-solana check` | `anchor/` is exactly what the nets generate today. A hand edit or a stale generation fails. |
| `pflow-solana coverage` | Every pflow-cel conformance vector is either run by the program generated from its net or listed, with a reason, in [`testdata/conformance-skips.json`](testdata/conformance-skips.json), and each listed net is still refused. |
| `anchor build` | Every generated program and its IDL compile with the pinned toolchain. |
| parity tests | Each program, in [LiteSVM](https://github.com/LiteSVM/litesvm), replays its net's trace. At every step it must accept or refuse the call with the same error code, leave every account in the state the net reached, and emit the same event. |
| conformance | Each program, in LiteSVM, against pflow-cel's vectors for its net: the vector's input marking is written into the program's accounts, the instruction is called with its bindings, and the program's verdict must be pflow-cel's. |
| mutants | Four programs are deliberately broken: a guard off by one, an arc assigning the wrong value, a guard clause dropped, an inhibitor misread. Each one's parity test has to fail. A test that cannot fail checks nothing. |

The full-state check covers more than the accounts a call touches. After
every step the test reads the marking account and every map entry over the
whole test pool (four keys, the zero address, three token ids), including
entries that must not exist.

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

The pins follow Anchor 1.2.2's
[recommended Solana version](https://www.anchor-lang.com/docs/updates/release-notes/1-2-2).
`make verify` was developed and passes on Linux x86_64. The install
script also covers macOS (arm64 and x86_64), but `make verify` has not been
run there. The Solana parts need about 3 GB in `~/.cache/solana` and
`~/.local/share/solana`. A cold `anchor build` takes about 15 minutes,
because every program is compiled twice: once for SBF and once for its
IDL.

**Localnet only.** Nothing here deploys to, or talks to, any cluster. The
program ids are derived from keypairs anyone can recompute (see below),
the programs are unaudited, and they do exactly what their nets say,
including whatever the nets leave unguarded.

## Example

go-pflow's ERC-20 net (`pflow_tokenmodel::erc::go_pflow::erc020`), in
go-pflow's DSL:

```go
Data("totalSupply", "uint256").
Data("balances", "map[address]uint256").Exported().
Action("transfer").Guard("balances[from] >= amount && to != address(0)").
Flow("balances", "transfer").Keys("from").
Flow("transfer", "balances").Keys("to").
```

becomes this instruction ([`anchor/programs/erc20/src/lib.rs`](anchor/programs/erc20/src/lib.rs)):

```rust
pub fn transfer(ctx: Context<Transfer>, from: Pubkey, to: Pubkey, amount: u64) -> Result<()> {
    let caller = ctx.accounts.caller.key();
    let program_id = ctx.program_id;
    // entry 0: balances[from]
    let bump_balances_from = rt::check_pda(&ctx.accounts.balances_from, &[BALANCES_SEED, from.as_ref()], program_id)?;
    let seeds_balances_from: &[&[u8]] = &[BALANCES_SEED, from.as_ref(), &[bump_balances_from]];
    let s_balances_from: u64 = rt::load::<BalancesEntry>(&ctx.accounts.balances_from, program_id)?.value;
    // entry 1: balances[to]
    let bump_balances_to = rt::check_pda(&ctx.accounts.balances_to, &[BALANCES_SEED, to.as_ref()], program_id)?;
    let seeds_balances_to: &[&[u8]] = &[BALANCES_SEED, to.as_ref(), &[bump_balances_to]];
    // guard: (balances[from] >= amount)
    let ok: bool = (s_balances_from as i128) >= (amount as i128);
    require!(ok, PflowError::TransferGuard0);
    // guard: (to != address(0))
    let ok: bool = to != Pubkey::default();
    require!(ok, PflowError::TransferGuard1);
    {
        let mut e = rt::load::<BalancesEntry>(&ctx.accounts.balances_from, program_id)?;
        e.value = e.value.checked_sub(amount).ok_or(PflowError::Underflow)?;
        rt::store(&ctx.accounts.balances_from, &e, seeds_balances_from, &ctx.accounts.caller, program_id)?;
    }
    {
        let mut e = rt::load::<BalancesEntry>(&ctx.accounts.balances_to, program_id)?;
        e.value = e.value.checked_add(amount).ok_or(PflowError::Overflow)?;
        rt::store(&ctx.accounts.balances_to, &e, seeds_balances_to, &ctx.accounts.caller, program_id)?;
    }
    ctx.accounts.marking.event_sequence = ctx.accounts.marking.event_sequence.checked_add(1).ok_or(PflowError::Overflow)?;
    emit!(TransferEvent { seq: ctx.accounts.marking.event_sequence, caller, from, to, amount });
    Ok(())
}
```

Its test ([`tests/parity.rs`](anchor/programs/erc20/tests/parity.rs)) replays
[`tests/trace.json`](anchor/programs/erc20/tests/trace.json), and a failure
names the step:

```text
step 86: transfer {"amount":"10","from":"k2","to":"k3"} by k1: the net accepts this but the program refused it (Some(6005))
```

That is the output when a mutant turns the `>=` above into `>`.

From Rust:

```rust
let schema = pflow_tokenmodel::erc::go_pflow::erc020("erc20");
let generated = pflow_solana::generate(&schema)?;
generated.lib_rs;      // the Anchor program
generated.parity_rs;   // its LiteSVM test
generated.trace_json;  // the trace the net produced
```

From the command line, with your own schema (tokenmodel JSON):

```sh
cargo run -- generate --out anchor --schema my-net.json
make verify
```

## How a net becomes a program

| Net | Program |
|---|---|
| token state (a place with tokens) | a `u64` field on the `Marking` account (PDA `["marking"]`) |
| scalar data state (`uint256`, `address`, `bool`) | a field on `Marking` |
| map data state `map[K1]..map[Kn]V` | one PDA per entry, seeds `[state id, k1, .., kn]`, holding `{State}Entry { value }`. An entry that was never written does not exist and reads as zero. It is created the first time a non-zero value is stored, with the caller paying rent. |
| transition | one instruction; plus `initialize`, which creates the marking with the net's initial tokens and makes the caller the authority |
| guard | one `require!` per top-level `&&` clause, each with its own error (`TransferGuard0`, ...) |
| input arc from a token state | the firing rule: `require!(tokens >= weight)`, then consume |
| read arc / inhibitor arc | `require!(tokens >= weight)` / `require!(tokens < weight)`, nothing consumed |
| output arc to a token state | produce `weight` (checked) |
| data arc, numeric | `-=` / `+=` the arc's `value` argument (default `amount`, or the arc's `weight` if it has one), checked: underflow and overflow refuse the call |
| data arc, `address` / `bool` | input clears the entry; output assigns `value` (default `to` / `isApproved`) |
| `caller` | the signer |
| privileged transitions (`mint`, as go-pflow's `onlyOwner` list) | `require_keys_eq!(caller, marking.authority)` |
| event | `#[event] {Action}Event { seq, caller, ..args }` |
| `uint256` | `u64`, as SPL Token uses. Guards compare in `i128`, so they are exact for any `u64`. |

**Why map entries are `UncheckedAccount`s.** One instruction can name the
same entry twice: `transfer` with `from == to`, for one. Two deserialized
`Account<T>` copies of one account would each write back their own view on
exit, and one update would be lost. So the handler checks each entry's PDA
and owner itself, and reads and writes the account data in place for
every operation, which keeps aliased entries exact. The traces include
aliased calls (accepted: 12 in `erc20`, 10 in `erc1155`, 7 in each bitwrap
counterpart), and the parity tests check them.

**The reference.** `pflow_solana::harness::Machine` executes the same
resolved plan off chain. Token states are fired by `pflow_tokenmodel::Runtime`,
pflow's own firing rule, so a weight, read arc or inhibitor arc means
exactly what it means in the editor. Guards are parsed by
`pflow_tokenmodel::guard`, the parser pflow-solidity uses.

**Program ids** are derived, not random. Program `name`'s keypair is the
ed25519 key whose seed is
`sha256("pflow-solana localnet program id v1: " + name)`. Generation is
then a pure function of the net, `check` can diff it, and `make keys`
writes the keypairs where `anchor build` expects them. Since anyone can
derive these keys, the programs are for localnet only.

## Parity with pflow-solidity

Both backends generate from the same nets in `pflow_tokenmodel::erc`.
pflow-solidity checks a Solidity contract against the net with Foundry.
pflow-solana checks an Anchor program against the net with LiteSVM. The
columns follow pflow-solidity's `docs/solidity.md`. "Fires" counts trace
steps the net and the program both accepted; "rejects" counts steps both
refused with the same error.

| Example | Origin | compiles | fires tests | rejects tests | untested transitions | constraints the net breaks |
|---|---|---|---|---|---|---|
| `erc20` | go-pflow ERC20Token | yes | 141 | 59 | none | none (`conservation`, `non_negative` hold in all 142 states) |
| `erc721` | go-pflow ERC721Token | yes | 81 | 119 | none | none seen in the trace, but the net can break `ownership` (see below) |
| `erc1155` | go-pflow ERC1155Token | yes | 111 | 89 | none | none (`conservation` holds in all 112 states) |
| `bitwrap_erc20` | bitwrap ERC20 | yes | 127 | 73 | none | (no constraints) |
| `bitwrap_erc721` | bitwrap ERC721 | yes | 85 | 115 | none | (no constraints) |
| `bitwrap_erc1155` | bitwrap ERC1155 | yes | 121 | 79 | none | (no constraints) |
| `coffeeshop` | this repo (token states) | yes | 44 | 156 | none | (no constraints) |
| `gate` | pflow-cel `Gate` (token states) | yes | 122 | 78 | none | (no constraints; its capacities are not in the schema, see below) |
| ERC4626 | bitwrap | refused | | | | guard calls `maxWithdraw(owner)`, which has no translation |
| ERC5725 | bitwrap | refused | | | | `VestingSchedule` struct state has no Solana mapping yet |
| ZKPoll | bitwrap | refused | | | | `weight` is used as both an integer and a bool |
| Combined | bitwrap | refused | | | | `VestingSchedule` struct state |

"Untested transitions": every transition in every trace is accepted at
least once. Every transition that can be refused (it has a guard, an
access rule, a token input or a decrement) is also refused at least once.
`approve` and `setApprovalForAll` have none of these, so nothing can
refuse them.

`coffeeshop` has no ERC counterpart. It is here because the ERC nets have
no token states: it exercises weighted arcs, read arcs, inhibitor arcs and
constant-weight data arcs. `gate` is pflow-cel's token-state net, taken
from its conformance vectors so that their firings of it run against a
program too.

How the two backends map the same net:

| | pflow-solidity | pflow-solana |
|---|---|---|
| target | Solidity ^0.8.20 contract | Anchor 1.2.2 program |
| state | contract storage | `Marking` PDA plus one PDA per map entry |
| integers | `uint256` | `u64`, checked |
| guard | `require(cond, "message")` per clause | `require!(cond, PflowError::{Action}Guard{n})` per clause |
| caller | `msg.sender` | the signer |
| access control | `onlyOwner` (`mint`) | `marking.authority` (`mint`) |
| event | `event X(epoch, seq, ..)` | `#[event] XEvent { seq, caller, .. }` |
| value-less address / bool output arc | `to` / `isApproved` | `to` / `isApproved` |
| consumed address / bool entry | deleted | cleared (and not created if absent) |
| validation | generated Foundry tests | generated LiteSVM tests plus a trace |
| test helpers | `unsafeBecomeOwner` etc. in `generate`, none in `generate_production` | none: the authority is set by `initialize` |

Other backends, from the same nets:
[pflow-solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity)
(Solidity, checked with Foundry) and
[pflow-cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) (CosmWasm,
CW20/CW721-style, with its own `make verify`).

## Conformance with pflow-cel

[pflow-cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel)
validates a proposed firing off chain: a net, an input marking, a
transition, its bindings and the output marking the proposal claims. It is
valid iff the input enables the transition, the guard (translated to CEL)
holds, and the output is exactly the input plus the transition's effect.
Its vectors, `crates/pflow-cel/testdata/conformance.json`, are committed
byte for byte in pflow-rs and go-pflow. They are a second oracle beside the
trace, written by hand rather than recorded from the reference machine.

The file is vendored in [`testdata/conformance.json`](testdata/conformance.json)
and pinned by sha256 (`conformance::VECTORS_SHA256`). Generation, `check`
and the tests refuse a file that drifted, and a test checks it is
byte-identical to the copy in pflow-rs at the rev `Cargo.toml` pins.

A program is held to the vectors of the net it was generated from, matched
by content. The generator translates each vector into the program's terms
(`tests/conformance.json`: addresses become test keys, nested maps become
entry keys). The program's LiteSVM test then writes the input marking into
its accounts, calls the instruction with the bindings, and calls the firing
valid iff the program accepts it and every account over the vector's key
pool then equals the output marking. That verdict must be pflow-cel's, for
the same reason:

| pflow-cel says | the program must |
|---|---|
| valid | accept, and reach exactly `marking_out` |
| `marking_mismatch` (a tampered output) | accept, and reach something else |
| `guard_false` | refuse with one of the guard's errors |
| `insufficient_tokens`, `inhibited` | refuse with `NotEnabled` |
| `underflow`, `overflow` | refuse with `Underflow`, `Overflow` |
| a malformed input, a missing or unknown binding, an unknown transition | not reach `marking_out`. Most of these cannot be encoded as a call to a typed instruction at all (an amount of `-5` or `2.5` is not a `u64`), so the program never sees them. |

The program's authority is not part of the net, so each vector's caller
holds it: the access rule on `mint` never decides a vector.

Today, of the 74 vectors:

| | vectors |
|---|---|
| run, and the program agrees | 43 (34 by the program's own verdict, 9 with no encoding as a call) |
| run, and the program disagrees (listed as findings) | 3 |
| skipped: ZKPoll is refused (`weight` is both a uint and a bool) | 4 |
| skipped: Shop is refused (`map[string]bool` has no Solana mapping) | 22 |
| skipped: ERC-5725 is refused (`VestingSchedule` struct state) | 1 |
| skipped: ERC-4626 is refused (guards call `maxWithdraw` / `maxRedeem`) | 1 |

The disagreements, in [`testdata/conformance-skips.json`](testdata/conformance-skips.json):

- `erc721-go-pflow-mint`: go-pflow's ERC-721 `mint` arc into
  `owners` (`map[uint256]address`) carries no value. pflow-cel reads the
  missing value as `amount`, an integer, which cannot be written to an
  address map, so the firing is malformed. pflow-solana (and
  pflow-solidity) read a value-less address output arc as `to`, so the
  program accepts the call and makes `to` the owner, which is the
  vector's `marking_out`.
- `gate-pair-over-capacity`, `gate-refill-at-capacity`: pflow-cel's `Gate`
  gives `ready` and `done` a capacity of 3. A tokenmodel schema has no
  capacity, so the generated program enforces none and accepts both
  firings.

A listed disagreement that starts agreeing fails the test, as does a
listed net that starts generating, a vector that is neither run nor listed,
or a listed vector that no longer exists.

## What the nets leave open

The programs are faithful, so they inherit their nets' choices. These are
choices in the example nets, not bugs in the generator. A real contract's
net would close them:

- go-pflow's and bitwrap's ERC-20 `transfer` and `burn` take `from` as an
  argument and do not check it against `caller`, so anyone can move anyone's
  balance (the traces do: step 86 above is `k1` moving `k2`'s tokens).
  `transferFrom` is the only path that checks an allowance.
- `approve` adds to the allowance (`+=`, an output arc), not sets it.
- `setApprovalForAll` takes `owner` as an argument and is unguarded.
- go-pflow's ERC-721 balances move by the `amount` argument, because its
  arcs carry no weight. bitwrap's ERC-721 writes `value: "1"` and moves
  exactly one, which pflow-solana reads as a constant. Minting with `amount = 0` gives a token an owner whose balance
  is 0 and breaks the net's own `ownership` constraint. A generator test
  (`constraint_checker_catches_what_the_net_allows`) shows it. The seeded
  200-step trace happens not to draw a zero-amount mint.
- bitwrap ERC-1155's `mintBatch` is not on the privileged list (only `mint`
  is), so anyone can call it.

## Not done yet

- Struct-valued states (`VestingSchedule`), and guards that call functions
  other than `address(0)` / `tokens("p")`: ERC-4626, ERC-5725 and Combined
  are refused with a reason rather than generated wrong.
- Constraints are checked on the reference machine, not on chain.
  pflow-solidity does not translate them either.
- An `anchor test` run against `solana-test-validator` or Surfpool. The
  parity tests use LiteSVM, which runs the same SBF program in-process and
  needs no validator.
- A TypeScript client. The IDLs are in `anchor/target/idl/` after a build.
- Map entries are never closed. A cleared entry keeps its rent.
- Place capacities (pflow-cel's `Gate` has them; a tokenmodel schema does
  not).

## Layout

```text
src/plan.rs       schema -> what each instruction must do (types, PDAs, ops, guards)
src/codegen.rs    plan -> Anchor program
src/harness.rs    plan -> reference machine (pflow's firing rule) -> trace
src/testgen.rs    plan -> LiteSVM parity test
src/constraints.rs the net's invariants, checked on the machine
src/examples.rs   the nets (pflow_tokenmodel::erc, plus coffeeshop and gate)
src/conformance.rs pflow-cel's vectors: the pin, translation, accounting
testdata/         conformance.json (vendored, sha256-pinned) and conformance-skips.json
anchor/           the generated Anchor workspace (committed; `make check` keeps it honest)
scripts/          install-toolchain.sh, verify.sh, mutants.sh
```

## License

MIT. Depends on [pflow-rs](https://github.com/pflow-xyz/pflow-rs) (MIT) by
git rev. The ERC nets are go-pflow's (MIT, pflow.xyz) and bitwrap-io's (MIT,
Stackdump.com LLC), as ported into `pflow_tokenmodel::erc`.

## Parity with the other backends

<!-- parity:begin (generated by `make generate`; do not edit) -->

| # | standard | solidity | anchor (this repo) | cosmwasm | cel |
|---|---|---|---|---|---|
| 1 | `pflow/Ownable` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 2/2 transitions, 9/9 vectors (+1 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 2 | `pflow/AccessControl` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 3/3 transitions, 10/10 vectors | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 3 | `pflow/AccessControlEnumerable` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 3/3 transitions, 10/10 vectors | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 4 | `pflow/ERC20` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 8/8 transitions, 25/25 vectors | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 5 | `pflow/ERC721` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 9/9 transitions, 26/26 vectors (+3 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 6 | `pflow/ERC1155` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 10/10 transitions, 30/30 vectors (+5 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 7 | `pflow/ERC2612` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 9/9 transitions, 26/26 vectors (+2 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 8 | `pflow/ERC1363` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 11/11 transitions, 29/30 vectors (+3 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 9 | `pflow/ERC4626` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 11/11 transitions, 32/32 vectors (+3 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 10 | `pflow/ERC4907` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 10/10 transitions, 25/26 vectors (+3 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 11 | `pflow/ERC5192` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 9/9 transitions, 25/25 vectors (+3 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 12 | `pflow/ERC5725` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 11/11 transitions, 27/27 vectors (+6 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 13 | `pflow/ZKPoll` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 6/6 transitions, 20/20 vectors (+6 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |
| 14 | `pflow/Combined` | [solidity](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-solidity) | 31/31 transitions, 66/67 vectors (+13 not a call) | [cosmwasm](https://github.com/pflow-xyz/pflow-cosmwasm) | [cel](https://github.com/pflow-xyz/pflow-rs/tree/main/crates/pflow-cel) |

<!-- parity:end -->
