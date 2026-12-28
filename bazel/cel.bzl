"""`model_cel`: the type-checked CEL of a model's proto_library, `<name>.cel.json` (tools/celcheck).

    model_cel(name = "model_cel", proto = ":model_proto")
    model_cel(name = "v1_to_v2", proto = ":v1_proto", migration = "v1_to_v2.migration.txtpb")

Each guard, set value, (conform.message).invariant and (buf.validate.message) rule becomes a cel-spec
`CheckedExpr` (protojson) under `checked`; CEL errors are entries of `errors` with their site and
line/column within the expression (the build does not fail on them; the front end reports them).
With `migration`, `proto` is the OLD model and only the migration's field values are checked.
"""

load("@protobuf//bazel/common:proto_info.bzl", "ProtoInfo")

def _impl(ctx):
    sets = ctx.attr.proto[ProtoInfo].transitive_descriptor_sets
    out = ctx.outputs.out
    args = ctx.actions.args()
    args.add_all(sets, before_each = "--descriptor-set")
    inputs = sets.to_list()
    if ctx.file.migration:
        args.add("--migration", ctx.file.migration)
        inputs.append(ctx.file.migration)
    args.add("--out", out)
    ctx.actions.run(
        executable = ctx.executable._celcheck,
        arguments = [args],
        inputs = inputs,
        outputs = [out],
        mnemonic = "CelCheck",
        progress_message = "Type-checking the CEL of %s" % ctx.attr.proto.label,
    )

model_cel = rule(
    implementation = _impl,
    attrs = {
        "proto": attr.label(mandatory = True, providers = [ProtoInfo], doc = "the model's proto_library (the old model's, with `migration`)"),
        "migration": attr.label(allow_single_file = [".txtpb"], doc = "a conform.Migration textproto to check instead of the model"),
        "_celcheck": attr.label(default = Label("//tools/celcheck"), executable = True, cfg = "exec"),
    },
    outputs = {"out": "%{name}.cel.json"},
    doc = "Type-checks the CEL of a model (tools/celcheck) into `<name>.cel.json`.",
)
