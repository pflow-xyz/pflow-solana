#!/usr/bin/env bash
# The parity tests must be able to fail. Each mutant below breaks one
# generated program the way a codegen bug would (a guard off by one, an arc
# that is not applied, the firing rule misread, a stale read, an unchecked
# total). For each: rebuild that program, run its harness test, and require
# the test to FAIL. The program is restored and rebuilt afterwards.
#
# The harness has three suites (anchor/harness, `pflow_harness::run`):
#   walk    the net's reference trace (pflow/trace.json), one seeded walk
#   cases   conformance v5: each vector from its own marking_in (conformance.json)
#   traces  conformance v6: paths from genesis, the state carried, the net's
#           invariants summed after every step (traces.json)
# `PFLOW_HARNESS_ONLY=walk|cases|traces` runs one of them. A mutant must be
# killed by the whole test; the table says which suites kill it alone. The
# last three mutants break the program only when an earlier transaction has
# left something behind (a self-transfer's stale read, a supply at int64
# max, an allowance an owner spends): they are what the traces are for.
#
# Run after `anchor build` (make verify does).
set -euo pipefail
cd "$(dirname "$0")/../anchor"
. ../toolchain.env

# program | file | text | replacement (first occurrence; every one with `all`) | what it breaks [| all]
# A text and a replacement may each hold several parts joined by `@@`
# (part i of the text becomes part i of the replacement).
mutants=(
  'pflow_erc20|programs/pflow_erc20/src/lib.rs|rt::ge(Some(s_balances_caller as i64), Some(value as i64))|rt::gt(Some(s_balances_caller as i64), Some(value as i64))|a guard off by one (>= becomes >)'
  'pflow_erc721|programs/pflow_erc721/src/lib.rs|e.value = to;|e.value = caller;|an output arc assigns the wrong value'
  'pflow_erc1155|programs/pflow_erc1155/src/lib.rs|if g1 != Some(true) { msg!("ERC1155MissingApprovalForAll({}, {})", caller, account);|if false { msg!("ERC1155MissingApprovalForAll({}, {})", caller, account);|a guard clause is dropped (burn without approval)'
  'coffeeshop|programs/coffeeshop/src/lib.rs|ctx.accounts.marking.cups < 1|ctx.accounts.marking.cups <= 1|an inhibitor arc is misread'
  'pflow_erc5192|programs/pflow_erc5192/src/lib.rs|if em0_on {|if true {|a conditional event (EIP-5192 Locked) is emitted unconditionally'
  'pflow_erc721|programs/pflow_erc721/src/lib.rs|if ok != Some(true) {|if false {|a view requirement (tokenURI of a missing token) is dropped'
  'pflow_erc721|programs/pflow_erc721/src/lib.rs|let g5: Option<bool> = Some(b_receiver_accepted);|let g5: Option<bool> = Some(true);|the receiver hook'"'"'s answer is ignored (every occurrence)|all'
  'pflow_erc20|programs/pflow_erc20/src/lib.rs|msg!("ERC20InsufficientBalance({}, {}, {})", caller, s_balances_caller, value)|msg!("ERC20InsufficientBalance({}, {}, {})", caller, value, s_balances_caller)|an OpenZeppelin error is logged with its arguments swapped'
  # v6: mutants only a carried state shows
  'pflow_erc20|programs/pflow_erc20/src/lib.rs|// input arc balances[caller]@@e.value = rt::credit(e.value, value)?;|let stale_to = rt::load::<BalancesEntry>(&ctx.accounts.balances_to, program_id)?.value; // input arc balances[caller]@@e.value = rt::credit(stale_to, value)?;|a transfer to yourself reads the recipient balance before debiting the sender (self-transfer creates tokens)'
  'pflow_erc20|programs/pflow_erc20/src/lib.rs|ctx.accounts.marking.total_supply = rt::credit(ctx.accounts.marking.total_supply, amount)?;|ctx.accounts.marking.total_supply = ctx.accounts.marking.total_supply.wrapping_add(amount);|mint'"'"'s totalSupply update is not checked (a mint to someone else at supply int64 max no longer refuses)'
  'pflow_erc20|programs/pflow_erc20/src/lib.rs|// input arc allowances[from][caller]|if from != caller // input arc allowances[from][caller]|transferFrom by the owner does not decrease the allowance'
)

restore() {
  for m in "${mutants[@]}"; do
    IFS='|' read -r _ file _ _ _ <<<"$m"
    if [ -f "$file.orig" ]; then mv "$file.orig" "$file" && touch "$file"; fi
  done
}
trap restore EXIT

log=/tmp/pflow-solana-mutant.log
run_suite() { # prog, suite ("" = the whole test)
  PFLOW_HARNESS_ONLY="$2" cargo test -q -p pflow_harness --test programs "$1" -- --exact >"$log.$2" 2>&1
}
mark() { if run_suite "$1" "$2"; then echo no; else echo KILLS; fi; }

killed=0
rows=()
for m in "${mutants[@]}"; do
  IFS='|' read -r prog file from to what all <<<"$m"
  cp "$file" "$file.orig"
  if [ "$all" = all ]; then
    FROM="$from" TO="$to" perl -0pi -e 'my @f = split /\@\@/, $ENV{FROM}; my @t = split /\@\@/, $ENV{TO}; for my $i (0..$#f) { my ($f, $t) = ($f[$i], $t[$i]); s/\Q$f\E/$t/g }' "$file"
  else
    FROM="$from" TO="$to" perl -0pi -e 'my @f = split /\@\@/, $ENV{FROM}; my @t = split /\@\@/, $ENV{TO}; for my $i (0..$#f) { my ($f, $t) = ($f[$i], $t[$i]); s/\Q$f\E/$t/ }' "$file"
  fi
  if cmp -s "$file" "$file.orig"; then
    echo "mutant $prog ($what): the pattern no longer matches the generated code" >&2
    exit 1
  fi
  anchor build -p "$prog" --tools-version "$PLATFORM_TOOLS_VERSION" >/dev/null 2>&1
  whole=$(mark "$prog" "")
  walk=$(mark "$prog" walk)
  cases=$(mark "$prog" cases)
  traces=$(mark "$prog" traces)
  if [ "$whole" = no ]; then
    echo "SURVIVED: $prog: $what -- no suite noticed" >&2
    exit 1
  fi
  echo "killed: $prog: $what ($(grep -m1 -A1 'panicked at' "$log." | tail -1 | cut -c1-160))"
  rows+=("| $prog | $what | $walk | $cases | $traces |")
  mv "$file.orig" "$file"
  touch "$file" # newer than the mutant's .so, so cargo rebuilds it
  anchor build -p "$prog" --tools-version "$PLATFORM_TOOLS_VERSION" >/dev/null 2>&1
  killed=$((killed + 1))
done
echo
echo "which suite kills each mutant on its own (KILLS = that suite alone fails):"
echo "| program | mutant | walk (trace.json) | cases (conformance.json) | traces (traces.json) |"
echo "|---|---|---|---|---|"
printf '%s\n' "${rows[@]}"
echo "mutants: $killed/${#mutants[@]} killed"
