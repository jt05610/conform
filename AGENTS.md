# AGENTS.md

For agents that change this repository. To build a system with Conform, read
[the skill](.claude/skills/conform/SKILL.md) instead.

Conform proves a model written in `.proto` files and runs it: `conform prove`, `draw`, `serve` and `migrate`.
[README.md](README.md) shows what that is for and lists the documents.

## Where things are

| Folder | What |
| --- | --- |
| `proto/conform` | the options that a model uses, and the history service of the server |
| `tools/celcheck` | Go: checks the types of the CEL in a model |
| `crates/conform-proto` | reads a model into the net that every other part uses, and draws it |
| `crates/conform-core` | the checker: which transition is allowed, and what it does |
| `crates/conform-verify` | the search, and the checks of the net's structure |
| `crates/conform-lean` | writes the Lean proofs and runs Lean |
| `crates/conform-engine` | takes transitions with the checker, in Postgres |
| `crates/conform-server` | `conform serve`: gRPC, messages, deadlines, calls to services |
| `crates/conform-cli` | the commands |
| `crates/conform-qc` | the laws, see below |
| `examples/pizzeria` | the zooming pizzeria tutorial |

## Build and test

Bazel builds and tests everything, and fetches what the tests need, Postgres and Lean included. Before you commit, run
all tests with clippy and rustfmt:

```sh
bazel test --config=lint //...
```

While you work, name only the targets you touch, such as `//crates/conform-engine/...`.

- A Rust integration test is a file in `tests/` of its crate. If it needs Postgres or Lean, name it in the `postgres` or
  `lean` list in the crate's `BUILD.bazel`; each test that uses Postgres gets a server of its own.
- The outputs in `examples/pizzeria/README.md` are compared with real ones. After a change to what a command prints, run
  `bazel run //examples/pizzeria:pizzeria_test -- --update` and read the difference. The blocks in `README.md` must stand in
  the example's README, so change them by hand.
- After a change to the models of the example, draw `net.svg` again: `conform draw pizzeria.proto net.svg` (and `levels/1..5/net.svg`), and regenerate the animation with `python3 animate.py levels/4/net.svg animated.svg`, and the state machine with
  `conform draw pizzeria.proto net.dot && python3 state_machine.py net.dot state_machine.png`.

## Rules

- A law is a rule about the source that a test enforces: the log is never edited, and no unverified model runs. Both are
  in [crates/conform-qc](crates/conform-qc/src/lib.rs), and each has a test that breaks it. If a law can prevent a class of
  defect, add it together with the fix.
- What a transition means is decided in one place, `conform-core`. The search and the engine use it, and do not repeat it.
- A claim in the documents needs evidence. If a change adds or removes a guarantee, change
  [docs/ASSURANCE.md](docs/ASSURANCE.md) in the same commit.
