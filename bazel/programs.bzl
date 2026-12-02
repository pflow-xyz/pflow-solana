"""The canonical standards as pflow-solana's programs, for //backends/anchor.

STANDARDS, LEGACY_NETS, standard_id, net_slug and std_tags are pflow-rs's
(`@pflow_rs//standards:standards.bzl`, the pflow_rs module at the rev
Cargo.toml pins; bazel/pins_test.sh holds the two pins equal). What is
pflow-solana's own is defined here: each standard's program (crate) name,
the local nets' programs, and the load-time drift check.
"""

load(
    "@pflow_rs//standards:standards.bzl",
    _LEGACY_NETS = "LEGACY_NETS",
    _STANDARDS = "STANDARDS",
    _net_slug = "net_slug",
    _standard_id = "standard_id",
    _std_tags = "std_tags",
)

STANDARDS = _STANDARDS
LEGACY_NETS = _LEGACY_NETS
standard_id = _standard_id
net_slug = _net_slug

BACKEND = "anchor"

# The programs generated from the local nets (pflow_solana::examples: the
# go-pflow and bitwrap ERC examples, coffeeshop, pflow-cel's Gate). They are
# not rows of the standard x backend matrix: //backends/anchor builds each
# and runs its trace and vectors (<program>_test, tagged `local`), and cargo's
# `make verify` does too, with the mutants.
LOCAL_PROGRAMS = [
    "erc20",
    "erc721",
    "erc1155",
    "bitwrap_erc20",
    "bitwrap_erc721",
    "bitwrap_erc1155",
    "coffeeshop",
    "gate",
]

# The local programs whose nets have no conformance vectors (so no
# pflow/conformance.json).
LOCAL_WITHOUT_VECTORS = ["coffeeshop"]

# The local programs whose nets have no conformance v6 traces (so no
# pflow/traces.json): the traces are the canonical standards' and
# pflow-cel's Gate.
LOCAL_WITHOUT_TRACES = [
    "erc20",
    "erc721",
    "erc1155",
    "bitwrap_erc20",
    "bitwrap_erc721",
    "bitwrap_erc1155",
    "coffeeshop",
]

# The files the generator writes for one program (pflow_solana::workspace::files).
PROGRAM_FILES = [
    "Cargo.toml",
    "src/lib.rs",
    "src/rt.rs",
    "pflow/spec.json",
    "pflow/trace.json",
    "pflow/conformance.json",
    "pflow/traces.json",
]

def program(std):
    """ERC20 -> pflow_erc20, AccessControlEnumerable ->
    pflow_access_control_enumerable, ZKPoll -> pflow_zkpoll: the crate
    pflow_solana::plan::crate_name gives the standard (snake case, an
    underscore only where a lower-case letter or digit meets an upper-case
    one). check_programs() fails the load if this and anchor/programs/
    disagree."""
    out = ""
    prev = ""
    for c in std.elems():
        if c.isupper() and prev and (prev.islower() or prev.isdigit()):
            out += "_"
        out += c.lower()
        prev = c
    return "pflow_" + out

def std_tags(std):
    """std:<Name> and backend:anchor, so `--test_tag_filters=std:ERC20`
    slices the matrix."""
    return _std_tags(std, BACKEND)

def check_programs():
    """Load-time drift check, called from the root package (which holds
    anchor/): the programs the standards and LOCAL_PROGRAMS name must be
    exactly the directories under anchor/programs/, each with every file the
    generator writes. A standard added in pflow-rs (STANDARDS) without its
    program, or a program without a row, fails every build."""
    want = sorted([program(s) for s in STANDARDS] + LOCAL_PROGRAMS)
    have = sorted({p.split("/")[2]: None for p in native.glob(["anchor/programs/*/Cargo.toml"])}.keys())
    if want != have:
        fail("bazel/programs.bzl: the standards' programs and LOCAL_PROGRAMS are {}, anchor/programs/ has {}: missing {}, not named {} (make generate, or update LOCAL_PROGRAMS)".format(
            want,
            have,
            [p for p in want if p not in have],
            [p for p in have if p not in want],
        ))
    for s in STANDARDS:
        p = program(s)
        files = native.glob(["anchor/programs/%s/**" % p])
        missing = [f for f in PROGRAM_FILES if "anchor/programs/%s/%s" % (p, f) not in files]
        if missing:
            fail("anchor/programs/%s (%s) lacks %s: make generate" % (p, standard_id(s), missing))
    for p in LOCAL_PROGRAMS:
        has = "anchor/programs/%s/pflow/conformance.json" % p in native.glob(["anchor/programs/%s/pflow/*" % p])
        if has == (p in LOCAL_WITHOUT_VECTORS):
            fail("anchor/programs/%s: pflow/conformance.json %s, LOCAL_WITHOUT_VECTORS says otherwise" % (p, "exists" if has else "is missing"))
        has = "anchor/programs/%s/pflow/traces.json" % p in native.glob(["anchor/programs/%s/pflow/*" % p])
        if has == (p in LOCAL_WITHOUT_TRACES):
            fail("anchor/programs/%s: pflow/traces.json %s, LOCAL_WITHOUT_TRACES says otherwise" % (p, "exists" if has else "is missing"))
