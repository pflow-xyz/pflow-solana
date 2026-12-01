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

# program | file | text | replacement (first occurrence) | what it breaks
mutants=(
  'pflow_erc20|programs/pflow_erc20/src/lib.rs|rt::ge(Some(s_balances_caller as i64), Some(value as i64))|rt::gt(Some(s_balances_caller as i64), Some(value as i64))|a guard off by one (>= becomes >)'
  'pflow_erc721|programs/pflow_erc721/src/lib.rs|e.value = to;|e.value = caller;|an output arc assigns the wrong value'
  'pflow_erc1155|programs/pflow_erc1155/src/lib.rs|require!(g1 == Some(true), PflowError::ERC1155MissingApprovalForAll);|let _ = g1;|a guard clause is dropped'
  'coffeeshop|programs/coffeeshop/src/lib.rs|ctx.accounts.marking.cups < 1|ctx.accounts.marking.cups <= 1|an inhibitor arc is misread'
  'pflow_erc5192|programs/pflow_erc5192/src/lib.rs|if em0_on {|if true {|a conditional event (EIP-5192 Locked) is emitted unconditionally'
  'pflow_erc721|programs/pflow_erc721/src/lib.rs|require!(ok == Some(true), PflowError::ERC721NonexistentToken);|let _ = ok;|a view requirement (tokenURI of a missing token) is dropped'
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
  IFS='|' read -r prog file from to what <<<"$m"
  cp "$file" "$file.orig"
  FROM="$from" TO="$to" perl -0pi -e 's/\Q$ENV{FROM}\E/$ENV{TO}/' "$file"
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
