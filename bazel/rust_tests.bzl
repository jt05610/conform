"""Bazel targets for a crate's Rust tests, with the inputs each test really has.

    conform_rust_tests(crate = ":conform_core")        # in crates/conform-core/BUILD.bazel

makes `<crate>_unit` (the `#[cfg(test)]` tests in src/) and one target per `tests/*.rs`, each with
only its own `tests/` data (fixtures, goldens) plus `tests/common/`. Because they are separate
targets, editing one test file re-runs one target, and a source change re-runs only the crates
that depend on it.

Cargo compiles `env!("CARGO_MANIFEST_DIR")` into the test as the crate directory; rules_rust would
put the sandbox's absolute path there (wrong at run time, and different on every machine, which
defeats the cache), so the target sets it to the package path: tests run with the runfiles root
as cwd.
"""

load("@rules_rust//rust:defs.bzl", "rust_test")
load("@rules_shell//shell:sh_test.bzl", "sh_test")

# A missing tool or service fails a test instead of skipping it. Every Rust test target carries these;
# require_env.rs asserts they arrive. Stable across runs.
REQUIRE_ENV = {"CONFORM_REQUIRE_LEAN": "1", "CONFORM_REQUIRE_PG": "1"}
_ENV = dict(REQUIRE_ENV, RUST_BACKTRACE = "1")
_LEAN = "@conform_lean_toolchain//:lean"

_POSTGRES = "@conform_test_postgres//:pg/bin/postgres"
_TEMPLATE = "//bazel:postgres_template"
PG_DATA = ["//bazel:with_postgres.sh", _POSTGRES, "@conform_test_postgres//:files", _TEMPLATE]
PG_ENV = {"CONFORM_POSTGRES": "$(rootpath %s)" % _POSTGRES, "CONFORM_POSTGRES_TEMPLATE": "$(rootpath %s)" % _TEMPLATE}

def _opt_impl(_settings, _attr):
    return {"//command_line_option:compilation_mode": "opt"}

_opt = transition(implementation = _opt_impl, inputs = [], outputs = ["//command_line_option:compilation_mode"])

def _optimized_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name)
    ctx.actions.symlink(output = out, target_file = ctx.executable.actual, is_executable = True)
    return [DefaultInfo(executable = out, runfiles = ctx.attr.actual[0][DefaultInfo].default_runfiles)]

# `actual` as `-c opt` builds it, for a test that computes for minutes without.
_optimized = rule(
    implementation = _optimized_impl,
    attrs = {"actual": attr.label(cfg = _opt, executable = True)},
    executable = True,
)

def test_data():
    """`tests/` files that are neither test crates nor shared modules: fixtures, goldens, guards."""
    return native.glob(["tests/**"], exclude = ["tests/*.rs", "tests/common/**"], allow_empty = True)

def conform_rust_tests(crate, deps = [], dev_deps = [], data = [], postgres = [], lean = [], proto = False, extra_data = {}, size = {}, timeout = {}, tags = {}, shards = {}, optimized = []):
    """Test targets for the crate in this package.

    Args:
      crate: the library under test (`:conform_x`).
      deps: the crate's own dependencies, which its integration tests may also use (the crate itself is added).
      dev_deps: dev-dependencies, for every test.
      data: extra data for every test (other crates' fixtures, the CLI binary).
      postgres: test names that use Postgres: each gets a server of its own (needs `proto`).
      lean: test names that run Lean, which with_tools.sh gives them as CONFORM_LEAN (needs `proto`).
      proto: the integration tests compile `.proto` models: each gets conform-proto's test helper
        (included with `#[path]`), protoc on PATH, celcheck and the conform options.
      extra_data: per test name, data only that test reads.
      size, timeout, tags: per test name overrides.
      shards: per test name (needs `proto`), in how many parts it runs at the same time, built with `-c opt`. The test splits itself by
        TEST_SHARD_INDEX and TEST_TOTAL_SHARDS, and touches TEST_SHARD_STATUS_FILE to say so.
      optimized: test names (needs `proto`) to build with `-c opt` in one part, with the programs that they run.
    """
    fixtures = test_data()
    common = native.glob(["tests/common/**"], allow_empty = True)
    pkg = native.package_name()
    if proto:
        helper = [] if pkg == "crates/conform-proto" else ["//crates/conform-proto:tests/common/mod.rs", "//crates/conform-proto:test_data"]
        common = common + helper[:1]
        data = data + [d for d in helper[1:] + ["//proto/conform:options.proto", "//tools/celcheck"] if d not in data]
    base = {"edition": "2021", "rustc_env": {"CARGO_MANIFEST_DIR": pkg}, "env": _ENV}

    names = [f[len("tests/"):-len(".rs")] for f in native.glob(["tests/*.rs"])]
    targets = [(crate[1:] + "_unit", {"crate": crate, "deps": dev_deps})] + [
        (n, {"srcs": ["tests/%s.rs" % n] + common, "crate_root": "tests/%s.rs" % n, "deps": [crate] + deps + dev_deps})
        for n in names
    ]
    for name, kw in targets:
        needs_pg = name in postgres
        needs_tools = proto and name != crate[1:] + "_unit"
        all_data = list(data) + extra_data.get(name, []) + fixtures
        args = dict(base, **kw)
        args["data"] = all_data
        args["compile_data"] = fixtures + [d for d in data if d.startswith("//") and ":test_data" in d]
        args["tags"] = tags.get(name, [])
        if (name in lean or needs_pg) and not needs_tools:
            fail("%s: only tests with `proto` are given Lean or Postgres" % name)
        if needs_tools:
            binary = ":%s_%s" % (name, "opt" if name in shards or name in optimized else "bin")
            tools = ["//bazel:tools", "//bazel:tools/protoc", binary] + ([_LEAN] if name in lean else [])
            env = dict(_ENV, **(PG_ENV if needs_pg else {}))
            if name in lean:
                env["CONFORM_LEAN"] = "$(rootpath %s)" % _LEAN
            rust_test(name = name + "_bin", tags = ["manual"], **{k: v for k, v in args.items() if k != "tags"})
            if name in shards or name in optimized:
                _optimized(name = name + "_opt", actual = name + "_bin", testonly = True, tags = ["manual"])
            sh_test(
                name = name,
                srcs = ["//bazel:with_postgres.sh" if needs_pg else "//bazel:with_tools.sh"],
                args = (["$(rootpath //bazel:with_tools.sh)"] if needs_pg else []) + ["$(rootpath //bazel:tools/protoc)", "$(rootpath %s)" % binary],
                data = tools + (["//bazel:with_tools.sh"] + PG_DATA if needs_pg else []),
                # `env` on the _bin rust_test is ignored when the sh_test execs it, so the wrapper carries it.
                env = env,
                tags = args["tags"],
                size = size.get(name, "small"),
                timeout = timeout.get(name, "moderate"),
                shard_count = shards.get(name),
            )
        else:
            rust_test(name = name, size = size.get(name, "small"), timeout = timeout.get(name, "short"), **args)
