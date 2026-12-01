#!/usr/bin/env bash
# //backends/anchor:<Name>_build (and :receiver_build): one Anchor program
# compiled to its .so by cargo-build-sbf, as `anchor build` does.
#
# NOT HERMETIC (docs/bazel.md), by design:
#   * Linux x86_64 only (the targets carry target_compatible_with);
#   * the toolchain is the one in $HOME that `make toolchain` installs
#     (scripts/install-toolchain.sh): Agave's cargo-build-sbf under
#     ~/.local/share/solana, platform-tools in ~/.cache/solana, crates from
#     ~/.cargo (downloaded on a miss), host cargo from ~/.cargo/bin for
#     `cargo metadata`. Its versions are checked against toolchain.env;
#   * one monolithic cargo run per program, sharing a cargo target directory
#     outside Bazel (~/.cache/pflow-solana/bazel-sbf-target) so the
#     dependencies compile once, not once per program. Cargo's lock on that
#     directory serializes the builds.
# The action is tagged no-sandbox, no-remote and requires-network: it is
# never sandboxed, never remotely cached, and never uploaded.
#
#   build_sbf.sh TOOLCHAIN_ENV WORKSPACE_TOML CARGO_LOCK MEMBER LIB OUT DEST=SRC...
#
# The cargo workspace is anchor/Cargo.toml with its members cut to MEMBER
# (programs/<crate> or receiver), anchor/Cargo.lock, and the member's files
# (DEST relative to MEMBER). Cargo prunes the lock to what the member uses;
# that it only removes packages, never changes a version, is checked below.
set -euo pipefail
env_file="$1"; ws_toml="$2"; lock="$3"; member="$4"; lib="$5"; out="$6"
shift 6

# shellcheck disable=SC1090
. "$env_file"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) ;;
  *) echo "build_sbf.sh: cargo-build-sbf targets are Linux x86_64 only" >&2; exit 1 ;;
esac

# Bazel's action environment has no HOME; the toolchain lives in the user's.
if [ -z "${HOME:-}" ] || [ ! -d "$HOME" ]; then
  HOME="$(getent passwd "$(id -u)" | cut -d: -f6)"
fi
export HOME
solana_bin="$HOME/.local/share/solana/install/active_release/bin"
export PATH="$HOME/.cargo/bin:$solana_bin:$PATH"

have_solana="$("$solana_bin/solana" --version 2>/dev/null || true)"
case "$have_solana" in
  *" ${SOLANA_VERSION} "*) ;;
  *) echo "build_sbf.sh: need Agave ${SOLANA_VERSION} in $solana_bin, have '${have_solana}': run make toolchain" >&2; exit 1 ;;
esac
have_anchor="$("$HOME/.local/bin/anchor" --version 2>/dev/null || true)"
case "$have_anchor" in
  *" ${ANCHOR_VERSION}") ;;
  *) echo "build_sbf.sh: need anchor ${ANCHOR_VERSION} in ~/.local/bin, have '${have_anchor}': run make toolchain" >&2; exit 1 ;;
esac

ws="$(mktemp -d "${TMPDIR:-/tmp}/pflow-sbf.XXXXXX")"
trap 'rm -rf "$ws"' EXIT
awk -v m="$member" '
  /^members = \[/ { print "members = [\"" m "\"]"; skip = 1; next }
  skip && /^\]/ { skip = 0; next }
  !skip
' "$ws_toml" >"$ws/Cargo.toml"
grep -q "^members = \[\"$member\"\]$" "$ws/Cargo.toml" || {
  echo "build_sbf.sh: could not cut $ws_toml's members to $member" >&2
  exit 1
}
cp "$lock" "$ws/Cargo.lock"
for pair in "$@"; do
  dest="$ws/$member/${pair%%=*}"
  mkdir -p "$(dirname "$dest")"
  cp "${pair#*=}" "$dest"
done

export CARGO_TARGET_DIR="$HOME/.cache/pflow-solana/bazel-sbf-target"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
mkdir -p "$CARGO_TARGET_DIR"
log="$ws/build.log"
if ! (cd "$ws" && cargo-build-sbf --manifest-path "$member/Cargo.toml" \
  --tools-version "$PLATFORM_TOOLS_VERSION" --sbf-out-dir "$ws/deploy") >"$log" 2>&1; then
  cat "$log" >&2
  exit 1
fi

# Built with anchor/Cargo.lock's versions: the pruned lock has no package
# version the committed one lacks.
pkgs() { awk '/^name = /{n=$3} /^version = /{print n, $3}' "$1" | sort -u; }
new="$(comm -23 <(pkgs "$ws/Cargo.lock") <(pkgs "$lock"))"
if [ -n "$new" ]; then
  echo "build_sbf.sh: cargo resolved versions anchor/Cargo.lock does not pin:" >&2
  echo "$new" >&2
  exit 1
fi

cp "$ws/deploy/$lib.so" "$out"
