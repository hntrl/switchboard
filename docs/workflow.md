# Workflow

Status: normative

## Setup

- Rust: rustup reads rust-toolchain.toml (1.101.0, edition 2024). Nothing to install by hand.
- `cargo install --locked cargo-deny`, or use a prebuilt binary.
- `cargo install cargo-insta`, for reviewing snapshots.
- Postgres 17: `cargo xtask db` starts one in Docker (container switchboard-postgres, port 5432) and prints the `export SWITCHBOARD_DATABASE_URL=...` line to run. Or point `SWITCHBOARD_DATABASE_URL` at any Postgres 17 you own. The conformance harness gives each .slt file its own database on it (`swb_conformance_<path>`), dropped and recreated on every run.

There are no migrations before 1.0. Dev databases are dropped and recreated.

## Inner loop

```sh
cargo check -p switchboard-<crate>            # while editing
cargo test -p switchboard-dialect -- <name>   # one test or a group
```

Keep to the crate you're changing. The full suite is the gate's job.

## Snapshots

Dialect snapshots map crates/dialect/tests/inputs/*.sql to crates/dialect/tests/snapshots/. Add an input, run the dialect tests, then accept the new or changed output with `cargo insta review`. The gate runs with `INSTA_UPDATE=no`, so an unaccepted snapshot fails it.

## Conformance

Scenarios are sqllogictest files at conformance/slt/<area>/<name>.slt. Each file runs on its own freshly created database on `SWITCHBOARD_DATABASE_URL`, so files never share state.

```sh
cargo xtask conformance subscriptions/        # files matching the filter; no filter runs all
```

The engine passes SQL straight to Postgres until the dialect has statements; then it goes through the `sql` path.

## Drift ratchet

The drift test parses every `sql` code block in docs/spec.md and skills/switchboard/SKILL.md with the dialect. Blocks it can't parse yet are listed in crates/dialect/tests/drift.pending, one per line as `<file>#<n> | <first line of the block>`. The test fails on a non-pending block that fails, a pending block that now parses, or a stale entry. Landing a statement means deleting its entries.

## Finish gate

```sh
cargo xtask gate
```

In order: `cargo fmt --check`, clippy on all targets with `-D warnings`, `cargo xtask boundaries`, `cargo deny check`, then `cargo test --workspace` with `INSTA_UPDATE=no`. Snapshots, drift and conformance all run inside the tests, so it needs `SWITCHBOARD_DATABASE_URL`. Run it once at the end. CI runs the same command against a Postgres 17 service.

## Randomized suites

Every randomized suite prints its seed as `SWITCHBOARD_SEED=<n>`. Replay a failure with `cargo xtask repro <n>`. Until a randomized suite exists, repro is a stub.
