"""`@conform_test_postgres`: the Postgres that the tests run, downloaded by checksum.

A test does not share a server: bazel/with_postgres.sh starts one for it from `//bazel:postgres_template`.
"""

_VERSION = "17.12.0"
_URL = "https://repo1.maven.org/maven2/io/zonky/test/postgres/embedded-postgres-binaries-{p}/{v}/embedded-postgres-binaries-{p}-{v}.jar"

_LINUX_AMD64 = ("linux-amd64", "7a8951dc117490f2d4161600836c8b1055306aff86e0a472aad55457651e5cbd")
_MAC_ARM64 = ("darwin-arm64v8", "31fcf0b329fa909e050c1bc615bdb0fd6180add1043c2612f5acd5a086449c0b")
_ARCHIVES = {
    ("linux", "amd64"): _LINUX_AMD64,
    ("linux", "x86_64"): _LINUX_AMD64,
    ("mac os x", "aarch64"): _MAC_ARM64,
    ("mac os x", "arm64"): _MAC_ARM64,
}

_BUILD = """package(default_visibility = ["//visibility:public"])

exports_files(["pg/bin/postgres", "pg/bin/initdb"])

filegroup(
    name = "files",
    srcs = glob(["pg/**"]),
)
"""

def _test_postgres_impl(rctx):
    key = (rctx.os.name.lower(), rctx.os.arch.lower())
    if key not in _ARCHIVES:
        fail("no pinned Postgres %s for %s/%s" % (_VERSION, key[0], key[1]))
    platform, sha256 = _ARCHIVES[key]
    rctx.download_and_extract(url = _URL.format(p = platform, v = _VERSION), sha256 = sha256, type = "zip", output = "jar")
    for f in rctx.path("jar").readdir():
        if f.basename.endswith(".txz"):
            rctx.extract(f, output = "pg")
    rctx.delete("jar")
    rctx.file("BUILD.bazel", _BUILD)

_test_postgres = repository_rule(implementation = _test_postgres_impl)

def _postgres_impl(_mctx):
    _test_postgres(name = "conform_test_postgres")

postgres = module_extension(implementation = _postgres_impl)
