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
  'erc20|programs/erc20/src/lib.rs|(s_balances_from as i128) >= (amount as i128)|(s_balances_from as i128) > (amount as i128)|a guard off by one (>= becomes >)'
  'erc721|programs/erc721/src/lib.rs|e.value = to;|e.value = caller;|an output arc assigns the wrong value'
  'erc1155|programs/erc1155/src/lib.rs|require!(ok, PflowError::BurnGuard1);|let _ = ok;|a guard clause is dropped'
  'coffeeshop|programs/coffeeshop/src/lib.rs|ctx.accounts.marking.cups < 1|ctx.accounts.marking.cups <= 1|an inhibitor arc is misread'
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
  if cargo test -q -p "$prog" >/tmp/pflow-solana-mutant.log 2>&1; then
    echo "SURVIVED: $prog: $what -- the parity test did not notice" >&2
    exit 1
  fi
  echo "killed: $prog: $what ($(grep -m1 -oE 'step [0-9]+[^)]*\)?' /tmp/pflow-solana-mutant.log || echo 'test failed'))"
  mv "$file.orig" "$file"
  touch "$file" # newer than the mutant's .so, so cargo rebuilds it
  anchor build -p "$prog" --tools-version "$PLATFORM_TOOLS_VERSION" >/dev/null 2>&1
  killed=$((killed + 1))
done
echo "mutants: $killed/${#mutants[@]} killed"
