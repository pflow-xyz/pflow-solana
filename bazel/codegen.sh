#!/usr/bin/env bash
# //backends/anchor:<Name>_codegen: the generator's program for one standard
# (`pflow-solana generate --only pflow/<Name>`), its files copied to the
# rule's declared outputs.
#
#   codegen.sh GENERATOR ID CRATE OUTDIR FILE...
#
# The generator writes a whole workspace into scratch; the program's
# directory must hold exactly FILE... (bazel/programs.bzl's PROGRAM_FILES),
# which are copied to OUTDIR/programs/CRATE/.
set -euo pipefail
gen="$1"; id="$2"; crate="$3"; outdir="$4"
shift 4
scratch="$(mktemp -d "${TMPDIR:-/tmp}/pflow-codegen.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT
if ! "$gen" generate --out "$scratch/anchor" --only "$id" >"$scratch/log" 2>&1; then
  cat "$scratch/log" >&2
  exit 1
fi
src="$scratch/anchor/programs/$crate"
got="$(cd "$src" && find . -type f | sed 's|^\./||' | sort)"
want="$(printf '%s\n' "$@" | sort)"
if [ "$got" != "$want" ]; then
  echo "codegen.sh: the generator wrote for $id:" >&2
  echo "$got" >&2
  echo "bazel/programs.bzl's PROGRAM_FILES are:" >&2
  echo "$want" >&2
  exit 1
fi
for f in "$@"; do
  mkdir -p "$(dirname "$outdir/programs/$crate/$f")"
  cp "$src/$f" "$outdir/programs/$crate/$f"
done
