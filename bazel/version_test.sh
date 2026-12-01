#!/usr/bin/env bash
# Fails unless Cargo.toml's [package] version is bazel/rust.bzl's VERSION
# (what Bazel gives CARGO_PKG_VERSION).
set -euo pipefail
cargo="$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$1")"
bzl="$(sed -n 's/^VERSION = "\(.*\)"/\1/p' "$2")"
if [ -z "$cargo" ] || [ "$cargo" != "$bzl" ]; then
  echo "Cargo.toml version is '$cargo', bazel/rust.bzl VERSION is '$bzl': make them equal" >&2
  exit 1
fi
echo "version $cargo"
