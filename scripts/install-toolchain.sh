#!/usr/bin/env bash
# Installs the pinned Solana (Agave) and Anchor toolchains into $HOME,
# nothing system-wide: the Anchor CLI binary from its GitHub release into
# ~/.local/bin, Agave with Anza's installer into ~/.local/share/solana.
# Idempotent: a version already installed is left alone.
set -euo pipefail
cd "$(dirname "$0")/.."
. ./toolchain.env

os="$(uname -s)-$(uname -m)"
case "$os" in
  Linux-x86_64) anchor_asset="anchor-${ANCHOR_VERSION}-x86_64-unknown-linux-gnu" ;;
  Darwin-arm64) anchor_asset="anchor-${ANCHOR_VERSION}-aarch64-apple-darwin" ;;
  Darwin-x86_64) anchor_asset="anchor-${ANCHOR_VERSION}-x86_64-apple-darwin" ;;
  *) echo "no prebuilt anchor for $os; install with: cargo install --git https://github.com/otter-sec/anchor --tag v${ANCHOR_VERSION} anchor-cli --locked" >&2; exit 1 ;;
esac

mkdir -p "$HOME/.local/bin"
anchor_bin="$HOME/.local/bin/anchor-${ANCHOR_VERSION}"
if [ ! -x "$anchor_bin" ]; then
  echo "installing anchor ${ANCHOR_VERSION}"
  curl -sSfL -o "$anchor_bin.tmp" "https://github.com/otter-sec/anchor/releases/download/v${ANCHOR_VERSION}/${anchor_asset}"
  chmod +x "$anchor_bin.tmp" && mv "$anchor_bin.tmp" "$anchor_bin"
fi
ln -sf "$anchor_bin" "$HOME/.local/bin/anchor"

solana_bin="$HOME/.local/share/solana/install/active_release/bin"
if ! "$solana_bin/solana" --version 2>/dev/null | grep -q "solana-cli ${SOLANA_VERSION} "; then
  echo "installing solana (agave) ${SOLANA_VERSION}"
  sh -c "$(curl -sSfL "https://release.anza.xyz/v${SOLANA_VERSION}/install")"
fi

export PATH="$HOME/.local/bin:$solana_bin:$PATH"
anchor --version
solana --version
echo
echo "add to your shell: export PATH=\"\$HOME/.local/bin:$solana_bin:\$PATH\""
