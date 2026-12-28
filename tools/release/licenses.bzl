"""The licence notices of everything linked into the released programs, taken from the build."""

load("@rules_python//python:defs.bzl", "PyInfo")

_Linked = provider(doc = "External code linked into a target.", fields = ["dirs", "srcs"])

def _linked_impl(target, ctx):
    deps = [
        dep[_Linked]
        for attr in ["deps", "embed", "implementation_deps"]
        for dep in getattr(ctx.rule.attr, attr, [])
        if _Linked in dep
    ]
    root = target.label.workspace_root
    srcs = [f for attr in ["srcs", "hdrs", "textual_hdrs"] for f in getattr(ctx.rule.files, attr, [])] if root else []
    return [_Linked(
        dirs = depset([root + "|" + target.label.package] if srcs else [], transitive = [d.dirs for d in deps]),
        srcs = depset(srcs, transitive = [d.srcs for d in deps]),
    )]

# proc_macro_deps and build scripts are not followed: their code is not in the program.
_linked = aspect(
    implementation = _linked_impl,
    attr_aspects = ["deps", "embed", "implementation_deps"],
)

def _notices_impl(ctx):
    go = ctx.toolchains["@rules_go//go:toolchain"].sdk.root_file
    rustc = ctx.toolchains["@rules_rust//rust:toolchain_type"].rustc
    notices = ctx.actions.declare_file("THIRD_PARTY_NOTICES.txt")
    rust_std = ctx.actions.declare_file("rust-standard-library.html")
    args = ctx.actions.args()
    args.add(notices)
    args.add(rust_std)
    args.add(go.owner.workspace_root)
    args.add(rustc.owner.workspace_root)
    args.add(ctx.file._lock)
    args.add_all(ctx.files._kept)
    args.add_all(depset(transitive = [b[_Linked].dirs for b in ctx.attr.binaries]))
    ctx.actions.run(
        executable = ctx.executable._notices,
        arguments = [args],
        inputs = depset([go, rustc, ctx.file._lock] + ctx.files._kept, transitive = [b[_Linked].srcs for b in ctx.attr.binaries]),
        outputs = [notices, rust_std],
        # A licence file is not a declared input: the tool reads it beside the sources,
        # which a sandbox hides, and no cache may answer for it.
        execution_requirements = {"no-sandbox": "1", "no-cache": "1", "no-remote": "1"},
        mnemonic = "Notices",
    )
    return [DefaultInfo(files = depset([notices, rust_std]))]

third_party_notices = rule(
    implementation = _notices_impl,
    attrs = {
        "binaries": attr.label_list(aspects = [_linked], cfg = "target"),
        "_kept": attr.label(default = "//tools/release:licences"),
        "_lock": attr.label(default = "//:Cargo.lock", allow_single_file = True),
        "_notices": attr.label(default = "//tools/release:notices_tool", executable = True, cfg = "exec", providers = [PyInfo]),
    },
    toolchains = ["@rules_go//go:toolchain", "@rules_rust//rust:toolchain_type"],
)
