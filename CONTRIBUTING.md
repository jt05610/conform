# Contributing

## Build and test

You need [Bazelisk](https://github.com/bazelbuild/bazelisk). Bazel fetches the rest, including the
Postgres that the tests use.

```sh
bazel build //...
bazel test --config=lint //...
```

`--config=lint` adds clippy and rustfmt. A change must pass this before it is merged.

[AGENTS.md](AGENTS.md) says what the repository is and where its documents are.

## What to expect

Conform is experimental. The model language, the command line and the database layout may change
between versions, and old behaviour is removed rather than kept alongside the new. Open an issue
before you start a large change. A reply or a merge may take a while, and not every proposal will
be taken.

A bug report is most useful with the model that shows the problem, the command you ran, what it
printed and the output of `conform --version`.

## Security problems

Do not open a public issue. Report it privately with
[GitHub's vulnerability report](https://github.com/jt05610/conform/security/advisories/new)
for this repository.
