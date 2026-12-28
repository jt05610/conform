"""`@conform_test_grpcurl`: the grpcurl that the test of examples/pizzeria calls the server with, downloaded by checksum."""

_VERSION = "1.9.4"
_URL = "https://github.com/fullstorydev/grpcurl/releases/download/v{v}/grpcurl_{v}_{p}.tar.gz"

_LINUX_AMD64 = ("linux_x86_64", "97e13d58d2733a0e62cd2571d1d5f0c02823f0d25282f08bddedf1ad9c5d1736")
_MAC_ARM64 = ("osx_arm64", "e0df111350acf8ee38f453f4e97e0474cfe1a987ee0c368ebe5383e6a4bccf25")
_ARCHIVES = {
    ("linux", "amd64"): _LINUX_AMD64,
    ("linux", "x86_64"): _LINUX_AMD64,
    ("mac os x", "aarch64"): _MAC_ARM64,
    ("mac os x", "arm64"): _MAC_ARM64,
}

def _test_grpcurl_impl(rctx):
    key = (rctx.os.name.lower(), rctx.os.arch.lower())
    if key not in _ARCHIVES:
        fail("no pinned grpcurl %s for %s/%s" % (_VERSION, key[0], key[1]))
    platform, sha256 = _ARCHIVES[key]
    rctx.download_and_extract(url = _URL.format(p = platform, v = _VERSION), sha256 = sha256)
    rctx.file("BUILD.bazel", """exports_files(["grpcurl"], visibility = ["//visibility:public"])\n""")

_test_grpcurl = repository_rule(implementation = _test_grpcurl_impl)

def _grpcurl_impl(_mctx):
    _test_grpcurl(name = "conform_test_grpcurl")

grpcurl = module_extension(implementation = _grpcurl_impl)
