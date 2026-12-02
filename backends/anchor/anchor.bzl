"""One row of the standard x backend matrix for the Anchor backend
(//backends/anchor; docs/bazel.md)."""

load("@rules_shell//shell:sh_test.bzl", "sh_test")
load("//bazel:programs.bzl", "LOCAL_WITHOUT_TRACES", "LOCAL_WITHOUT_VECTORS", "PROGRAM_FILES", "program", "standard_id", "std_tags")

# cargo-build-sbf runs on Linux x86_64 only; elsewhere the build and every
# test over its .so are skipped by `bazel test //...`, not failed.
LINUX_X86_64 = [
    "@platforms//os:linux",
    "@platforms//cpu:x86_64",
]

# The cargo-build-sbf action is not hermetic (bazel/build_sbf.sh): never
# sandboxed, never remotely cached, and it may fetch crates.
NON_HERMETIC = [
    "no-sandbox",
    "no-remote",
    "requires-network",
]

def sbf_build(name, member, lib, files, tags):
    """A genrule around bazel/build_sbf.sh: deploy/<lib>.so from the member's
    files (a dict DEST -> label) in anchor/'s workspace and lock."""
    srcs = [
        "//:toolchain.env",
        "//:anchor/Cargo.toml",
        "//:anchor/Cargo.lock",
    ] + files.values()
    native.genrule(
        name = name,
        srcs = srcs,
        outs = ["deploy/%s.so" % lib],
        cmd = " ".join([
            "$(execpath //bazel:build_sbf.sh)",
            "$(execpath //:toolchain.env)",
            "$(execpath //:anchor/Cargo.toml)",
            "$(execpath //:anchor/Cargo.lock)",
            member,
            lib,
            "$@",
        ] + ["%s=$(execpath %s)" % (d, l) for d, l in files.items()]),
        tools = ["//bazel:build_sbf.sh"],
        tags = tags + NON_HERMETIC,
        target_compatible_with = LINUX_X86_64,
    )

def anchor_row(std):
    """The targets of one standard, each tagged std:<Name> and backend:anchor:

    <Name>_codegen       the generator's program for it (gen/programs/<crate>/...)
    <Name>_codegen_test  that is the committed anchor/programs/<crate>/
    <Name>_build         deploy/<crate>.so, by cargo-build-sbf (NOT hermetic)
    <Name>_test          the LiteSVM parity trace: the net's reference trace,
                         step by step, against the .so
    <Name>_conformance   its slice of the conformance vectors (:split) against
                         the .so, each as the generator predicted
    <Name>_traces        conformance v6: its slice's traces from genesis against
                         the .so, the state carried, each of the net's
                         invariants summed after every step
    <Name>_verify        all of the above
    """
    p = program(std)
    tags = std_tags(std)
    gen = "gen/programs/%s/" % p

    native.genrule(
        name = std + "_codegen",
        outs = [gen + f for f in PROGRAM_FILES],
        cmd = " ".join([
            "$(execpath //bazel:codegen.sh)",
            "$(execpath //:pflow-solana)",
            standard_id(std),
            p,
            "$(RULEDIR)/gen",
        ] + PROGRAM_FILES),
        tools = [
            "//:pflow-solana",
            "//bazel:codegen.sh",
        ],
        tags = tags,
    )

    sh_test(
        name = std + "_codegen_test",
        size = "small",
        srcs = ["//bazel:same_files.sh"],
        args = [
            "$(rootpath %s%s)=$(rootpath //:anchor/programs/%s/%s)" % (gen, f, p, f)
            for f in PROGRAM_FILES
        ],
        data = [gen + f for f in PROGRAM_FILES] +
               ["//:anchor/programs/%s/%s" % (p, f) for f in PROGRAM_FILES],
        tags = tags,
    )

    sbf_build(
        name = std + "_build",
        member = "programs/" + p,
        lib = p,
        files = {f: gen + f for f in PROGRAM_FILES if not f.startswith("pflow/")},
        tags = tags,
    )

    env = {
        "PFLOW_PROGRAM": p,
        "PFLOW_ANCHOR_DIR": native.package_name() + "/gen",
        "PFLOW_DEPLOY_DIR": native.package_name() + "/deploy",
    }
    deploy = [
        "deploy/%s.so" % p,
        "deploy/pflow_receiver.so",
    ]

    sh_test(
        name = std + "_test",
        size = "medium",
        srcs = ["//bazel:run_with_env.sh"],
        args = ["$(rootpath :harness)"],
        data = [
            ":harness",
            gen + "pflow/spec.json",
            gen + "pflow/trace.json",
        ] + deploy,
        env = dict(env, PFLOW_PART = "trace"),
        tags = tags,
    )

    sh_test(
        name = std + "_conformance",
        size = "medium",
        srcs = ["//bazel:run_with_env.sh"],
        args = ["$(rootpath :harness)"],
        data = [
            ":harness",
            gen + "pflow/spec.json",
            gen + "pflow/conformance.json",
            "vectors/%s.json" % std,
        ] + deploy,
        env = dict(
            env,
            PFLOW_PART = "conformance",
            PFLOW_NET = standard_id(std),
            PFLOW_VECTORS_SLICE = "$(rootpath vectors/%s.json)" % std,
        ),
        tags = tags,
    )

    sh_test(
        name = std + "_traces",
        size = "medium",
        srcs = ["//bazel:run_with_env.sh"],
        args = ["$(rootpath :harness)"],
        data = [
            ":harness",
            gen + "pflow/spec.json",
            gen + "pflow/traces.json",
            "vectors/%s.json" % std,
        ] + deploy,
        env = dict(
            env,
            PFLOW_PART = "traces",
            PFLOW_NET = standard_id(std),
            PFLOW_VECTORS_SLICE = "$(rootpath vectors/%s.json)" % std,
        ),
        tags = tags,
    )

    native.test_suite(
        name = std + "_verify",
        tags = tags,
        tests = [
            std + "_codegen_test",
            std + "_test",
            std + "_conformance",
            std + "_traces",
        ],
    )

def local_row(p):
    """A local net's program (bazel/programs.bzl's LOCAL_PROGRAMS), from the
    committed anchor/programs/<p>/: <p>_build (its .so, NOT hermetic) and
    <p>_test (its trace and its vectors, if any, in LiteSVM:
    pflow_harness::run, as cargo's harness test does). Tagged `local` and
    backend:anchor."""
    tags = ["local", "backend:anchor"]
    src = "//:anchor/programs/%s/" % p
    sbf_build(
        name = p + "_build",
        member = "programs/" + p,
        lib = p,
        files = {f: src + f for f in PROGRAM_FILES if not f.startswith("pflow/")},
        tags = tags,
    )
    pflow = ["pflow/spec.json", "pflow/trace.json"]
    if p not in LOCAL_WITHOUT_VECTORS:
        pflow.append("pflow/conformance.json")
    if p not in LOCAL_WITHOUT_TRACES:
        pflow.append("pflow/traces.json")
    sh_test(
        name = p + "_test",
        size = "medium",
        srcs = ["//bazel:run_with_env.sh"],
        args = ["$(rootpath :harness)"],
        data = [":harness"] + [src + f for f in pflow] + [
            "deploy/%s.so" % p,
            "deploy/pflow_receiver.so",
        ],
        env = {
            "PFLOW_PROGRAM": p,
            "PFLOW_PART": "run",
            "PFLOW_ANCHOR_DIR": "anchor",
            "PFLOW_DEPLOY_DIR": native.package_name() + "/deploy",
        },
        tags = tags,
    )
