#!/usr/bin/env bash
# Runs a compiled binary (its first argument) with the rest of the arguments,
# under the environment the test target set. Lets one harness binary serve
# every per-standard target (//backends/anchor), each with its own data and
# env, instead of compiling the same source once per standard.
set -euo pipefail
bin="$1"
shift
exec "$bin" "$@"
