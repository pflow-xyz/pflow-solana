"""Shared shapes for pflow-solana's BUILD files (docs/bazel.md)."""

load("@crates//:defs.bzl", "aliases", "all_crate_deps")
load("@rules_rust//rust:defs.bzl", "rust_binary", "rust_library", "rust_test")

# Cargo.toml's package version: rules_rust sets CARGO_PKG_VERSION from it,
# and the generator writes it into every generated file's header.
# //:version_test holds it to Cargo.toml.
VERSION = "0.1.0"

# The generator's include_str!s, relative to src/.
GENERATOR_DATA = [
    "//:templates/harness.rs",
    "//:templates/receiver.rs",
    "//:testdata/conformance.json",
    "//:testdata/conformance-skips.json",
    "//:toolchain.env",
]

def generator_crate(name):
    """The generator's library (src/lib.rs) and its unit tests (:unit_test),
    in the root package, with its crates.io deps from Cargo.lock."""
    rust_library(
        name = name,
        srcs = native.glob(["src/**/*.rs"], exclude = ["src/main.rs"]),
        crate_root = "src/lib.rs",
        aliases = aliases(),
        compile_data = GENERATOR_DATA,
        version = VERSION,
        deps = all_crate_deps(normal = True),
        proc_macro_deps = all_crate_deps(proc_macro = True),
        visibility = ["//visibility:public"],
    )
    rust_test(
        name = "unit_test",
        size = "small",
        crate = ":" + name,
        aliases = aliases(normal_dev = True, proc_macro_dev = True),
        compile_data = GENERATOR_DATA,
        version = VERSION,
        deps = all_crate_deps(normal_dev = True),
        proc_macro_deps = all_crate_deps(proc_macro_dev = True),
    )

def generator_binary(name, crate):
    """The `pflow-solana` CLI (src/main.rs)."""
    rust_binary(
        name = name,
        srcs = ["src/main.rs"],
        aliases = aliases(),
        version = VERSION,
        deps = [crate] + all_crate_deps(normal = True),
        proc_macro_deps = all_crate_deps(proc_macro = True),
        visibility = ["//visibility:public"],
    )

def integration_test(name, crate, data = [], **kwargs):
    """tests/<name>.rs as its own test binary, as cargo builds it: :<name>_test.
    It runs in the runfiles root, where the root package's data files sit at
    their repo paths (README.md, manifests/anchor.json), as under cargo."""
    rust_test(
        name = name + "_test",
        srcs = ["tests/%s.rs" % name],
        crate_root = "tests/%s.rs" % name,
        aliases = aliases(normal_dev = True, proc_macro_dev = True),
        data = data,
        version = VERSION,
        deps = [crate] + all_crate_deps(normal = True, normal_dev = True),
        proc_macro_deps = all_crate_deps(proc_macro = True, proc_macro_dev = True),
        **kwargs
    )
