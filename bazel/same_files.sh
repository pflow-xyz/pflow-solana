#!/usr/bin/env bash
# Fails unless each GOT=WANT pair of files is byte-identical: Bazel's
# per-standard `make check-generated` (//backends/anchor:<Name>_codegen_test).
set -euo pipefail
rc=0
for pair in "$@"; do
  got="${pair%%=*}"
  want="${pair#*=}"
  if ! cmp -s "$got" "$want"; then
    echo "differs from the generator's output: $want (regenerate: make generate)" >&2
    diff -u "$want" "$got" | head -40 >&2 || true
    rc=1
  fi
done
if [ $rc -eq 0 ]; then echo "$# files match the generator"; fi
exit $rc
