#!/usr/bin/env bash
# The parity tests must be able to fail. Each mutant below breaks one
# generated program the way a codegen bug would (a guard off by one, an arc
# that is not applied, the firing rule misread). For each: rebuild that
# program, run its parity test, and require the test to FAIL. The program is
# restored and rebuilt afterwards.
#
# Run after `anchor build` (make verify does).
set -euo pipefail
cd "$(dirname "$0")/../anchor"
. ../toolchain.env

# program | file | text | replacement (first occurrence; every one with `all`) | what it breaks [| all]
mutants=(
  'pflow_erc20|programs/pflow_erc20/src/lib.rs|rt::ge(Some(s_balances_caller as i64), Some(value as i64))|rt::gt(Some(s_balances_caller as i64), Some(value as i64))|a guard off by one (>= becomes >)'
  'pflow_erc721|programs/pflow_erc721/src/lib.rs|e.value = to;|e.value = caller;|an output arc assigns the wrong value'
  'pflow_erc1155|programs/pflow_erc1155/src/lib.rs|if g1 != Some(true) { msg!("ERC1155MissingApprovalForAll({}, {})", caller, account);|if false { msg!("ERC1155MissingApprovalForAll({}, {})", caller, account);|a guard clause is dropped (burn without approval)'
  'coffeeshop|programs/coffeeshop/src/lib.rs|ctx.accounts.marking.cups < 1|ctx.accounts.marking.cups <= 1|an inhibitor arc is misread'
  'pflow_erc5192|programs/pflow_erc5192/src/lib.rs|if em0_on {|if true {|a conditional event (EIP-5192 Locked) is emitted unconditionally'
  'pflow_erc721|programs/pflow_erc721/src/lib.rs|if ok != Some(true) {|if false {|a view requirement (tokenURI of a missing token) is dropped'
  'pflow_erc721|programs/pflow_erc721/src/lib.rs|let g5: Option<bool> = Some(b_receiver_accepted);|let g5: Option<bool> = Some(true);|the receiver hook'"'"'s answer is ignored (every occurrence)|all'
  'pflow_erc20|programs/pflow_erc20/src/lib.rs|msg!("ERC20InsufficientBalance({}, {}, {})", caller, s_balances_caller, value)|msg!("ERC20InsufficientBalance({}, {}, {})", caller, value, s_balances_caller)|an OpenZeppelin error is logged with its arguments swapped'
)

restore() {
  for m in "${mutants[@]}"; do
    IFS='|' read -r _ file _ _ _ <<<"$m"
    if [ -f "$file.orig" ]; then mv "$file.orig" "$file" && touch "$file"; fi
  done
}
trap restore EXIT

killed=0
for m in "${mutants[@]}"; do
  IFS='|' read -r prog file from to what all <<<"$m"
  cp "$file" "$file.orig"
  if [ "$all" = all ]; then
    FROM="$from" TO="$to" perl -0pi -e 's/\Q$ENV{FROM}\E/$ENV{TO}/g' "$file"
  else
    FROM="$from" TO="$to" perl -0pi -e 's/\Q$ENV{FROM}\E/$ENV{TO}/' "$file"
  fi
  if cmp -s "$file" "$file.orig"; then
    echo "mutant $prog ($what): the pattern no longer matches the generated code" >&2
    exit 1
  fi
  anchor build -p "$prog" --tools-version "$PLATFORM_TOOLS_VERSION" >/dev/null 2>&1
  if cargo test -q -p pflow_harness --test programs "$prog" -- --exact >/tmp/pflow-solana-mutant.log 2>&1; then
    echo "SURVIVED: $prog: $what -- the parity test did not notice" >&2
    exit 1
  fi
  echo "killed: $prog: $what ($(grep -m1 -A1 'panicked at' /tmp/pflow-solana-mutant.log | tail -1 | cut -c1-160))"
  mv "$file.orig" "$file"
  touch "$file" # newer than the mutant's .so, so cargo rebuilds it
  anchor build -p "$prog" --tools-version "$PLATFORM_TOOLS_VERSION" >/dev/null 2>&1
  killed=$((killed + 1))
done
echo "mutants: $killed/${#mutants[@]} killed"
