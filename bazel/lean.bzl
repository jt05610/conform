"""`@conform_lean_toolchain//:lean`: the Lean 4 that the proof tests run.

A local Lean 4 is used when there is one (CONFORM_LEAN, PATH, ~/.elan/bin/lean,
~/.local/share/conform/lean/bin/lean, /opt/homebrew/bin/lean, /usr/local/bin/lean). An elan shim reads
~/.elan/settings.toml at run time, which the Bazel sandbox may hide, so the repository links the real
toolchain that `lean --print-prefix` names: `toolchain/bin/lean` with `toolchain/lib/lean` beside it.
Without a local Lean, the pinned release below is downloaded (by checksum) into the repository.
"""

_VERSION = "4.37.1"

_ARCHIVES = {
    ("linux", "amd64"): ("linux", "dd354d8f12414de3ca9c53290c70c38f4272bd6d6c9b659da24fd3438873bea1"),
    ("linux", "x86_64"): ("linux", "dd354d8f12414de3ca9c53290c70c38f4272bd6d6c9b659da24fd3438873bea1"),
    ("mac os x", "aarch64"): ("darwin_aarch64", "0df6123af7fc756bd9f5688afebf700f1bf6412d997e581b27e341afb45c8a75"),
    ("mac os x", "arm64"): ("darwin_aarch64", "0df6123af7fc756bd9f5688afebf700f1bf6412d997e581b27e341afb45c8a75"),
    ("mac os x", "x86_64"): ("darwin", "ec5de78c1ee5749b68de230e7181211d99ab79517b674d63f05ddeee94682b27"),
}

_BUILD = """exports_files(["toolchain/bin/lean"])

alias(
    name = "lean",
    actual = "toolchain/bin/lean",
    visibility = ["//visibility:public"],
)
"""

def _local_prefix(rctx):
    home = rctx.getenv("HOME", "")
    candidates = [rctx.getenv("CONFORM_LEAN", ""), rctx.which("lean")]
    if home:
        candidates += [home + "/.elan/bin/lean", home + "/.local/share/conform/lean/bin/lean"]
    candidates += ["/opt/homebrew/bin/lean", "/usr/local/bin/lean"]
    for c in candidates:
        if not c or not rctx.path(str(c)).exists:
            continue
        res = rctx.execute([str(c), "--print-prefix"])
        prefix = res.stdout.strip()
        if res.return_code == 0 and prefix and rctx.path(prefix + "/bin/lean").exists:
            return prefix
    return None

def _lean_toolchain_impl(rctx):
    prefix = _local_prefix(rctx)
    if prefix:
        rctx.symlink(prefix, "toolchain")
    else:
        key = (rctx.os.name.lower(), rctx.os.arch.lower())
        if key not in _ARCHIVES:
            fail("no local Lean 4 and no pinned Lean %s release for %s/%s; install Lean or set CONFORM_LEAN" % (_VERSION, key[0], key[1]))
        platform, sha256 = _ARCHIVES[key]
        rctx.download_and_extract(
            url = "https://github.com/leanprover/lean4/releases/download/v%s/lean-%s-%s.tar.zst" % (_VERSION, _VERSION, platform),
            sha256 = sha256,
            output = "toolchain",
            stripPrefix = "lean-%s-%s" % (_VERSION, platform),
        )
    rctx.file("BUILD.bazel", _BUILD)

lean_toolchain = repository_rule(
    implementation = _lean_toolchain_impl,
    doc = "Links the local Lean 4 toolchain, or downloads the pinned release.",
)

def _lean_impl(_mctx):
    lean_toolchain(name = "conform_lean_toolchain")

lean = module_extension(implementation = _lean_impl)
