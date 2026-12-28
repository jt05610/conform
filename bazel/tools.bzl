"""`tools`: a directory of the hermetic `protoc` that tests put on PATH (see with_tools.sh).

Bazel's protoc has no bundled includes, so `include/google/protobuf/descriptor.proto` (for protos that
declare options) and the `Duration`, `Struct` and `Timestamp` types sit beside it; tests pass
`--proto_path=<dir of protoc>/include`.
"""

load("@protobuf//bazel/common:proto_info.bzl", "ProtoInfo")

def _impl(ctx):
    protoc_link = ctx.actions.declare_file(ctx.label.name + "/protoc")
    ctx.actions.symlink(output = protoc_link, target_file = ctx.executable._protoc, is_executable = True)
    descriptor_link = ctx.actions.declare_file(ctx.label.name + "/include/google/protobuf/descriptor.proto")
    ctx.actions.symlink(output = descriptor_link, target_file = ctx.file._descriptor_proto)
    links = [protoc_link, descriptor_link]
    for lib in ctx.attr._well_known:
        for src in lib[ProtoInfo].direct_sources:
            link = ctx.actions.declare_file(ctx.label.name + "/include/google/protobuf/" + src.basename)
            ctx.actions.symlink(output = link, target_file = src)
            links.append(link)
    runfiles = ctx.runfiles(files = links).merge(ctx.attr._protoc[DefaultInfo].default_runfiles)
    return [DefaultInfo(files = depset(links), runfiles = runfiles)]

tools = rule(
    implementation = _impl,
    outputs = {"protoc": "%{name}/protoc"},
    attrs = {
        "_protoc": attr.label(default = Label("@protobuf//:protoc"), executable = True, cfg = "target"),
        "_descriptor_proto": attr.label(default = Label("@protobuf//:descriptor_proto_srcs"), allow_single_file = True),
        "_well_known": attr.label_list(
            default = [
                Label("@protobuf//:duration_proto"),
                Label("@protobuf//:struct_proto"),
                Label("@protobuf//:timestamp_proto"),
            ],
            providers = [ProtoInfo],
        ),
    },
)
