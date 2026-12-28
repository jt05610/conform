//! Meta-test: the `CONFORM_REQUIRE_*` variables of bazel/rust_tests.bzl must reach the test process.
//! Under Bazel (TEST_TARGET set) a macro change that drops them fails here; under Cargo it is a no-op.

#[test]
fn require_env_reaches_test() {
    if std::env::var_os("TEST_TARGET").is_none() {
        return;
    }
    for v in ["CONFORM_REQUIRE_LEAN", "CONFORM_REQUIRE_PG"] {
        assert_eq!(
            std::env::var(v).as_deref(),
            Ok("1"),
            "{v} did not reach the test: fix bazel/rust_tests.bzl"
        );
    }
}
