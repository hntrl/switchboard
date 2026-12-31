# Workflow

Status: normative

## Setup

- Rust: rustup reads rust-toolchain.toml, which follows the stable channel. CI uses the stable its runner comes with, which can be a release behind, so `rust-version` in Cargo.toml has to allow that one.
- `cargo install --locked cargo-deny`, or use a prebuilt binary.
- `cargo install cargo-insta`, for reviewing snapshots.
- [uv](https://docs.astral.sh/uv/), for the Python packages. It installs everything else they need, Python included.
- Postgres 17: nothing to do. Building crates/postgres downloads it with `curl`, once for each build profile, and every test process starts its own. It won't run as root, so use an ordinary user, also in a container.

There are no migrations before 1.0. Dev databases are dropped and recreated.

## Postgres

crates/postgres/build.rs pins a release of [theseus-rs/postgresql-binaries](https://github.com/theseus-rs/postgresql-binaries) by the SHA-256 of each platform's archive, and packs only what the server runs. To move to a newer 17.x, change the version and the four hashes, which are on the release's page. If Postgres then doesn't start, look for a library that `LIBRARIES` leaves out.

## Inner loop

```sh
cargo check -p switchboard-<crate>            # while editing
cargo test -p switchboard-dialect -- <name>   # one test or a group
```

Keep to the crate you're changing. The full suite is the gate's job.

## Snapshots

Dialect snapshots map crates/dialect/tests/inputs/*.sql to crates/dialect/tests/snapshots/. Add an input, run the dialect tests, then accept the new or changed output with `cargo insta review`. The gate runs with `INSTA_UPDATE=no`, so an unaccepted snapshot fails it.

## Conformance

Scenarios are sqllogictest files at conformance/slt/<area>/<name>.slt. Each file runs on its own freshly created database (`swb_conformance_<path>`), so files never share state. Each test process runs a Postgres on the first free data directory in .postgres, and stops it when it ends. The databases stay there until the next run, to look into.

```sh
cargo xtask conformance subscriptions/        # files matching the filter; no filter runs all
```

Statements go through the `run_statement` tool's own path. Each named `connection` in a file is another caller: `caller-1`, `caller-2` and so on, in order of first use. `statement count` counts the events an insert added, so not duplicates.

**MCP Events.** The gate attaches one Switchboard to another. After changing crates/mcp-events, also attach the reference server (`npx @modelcontextprotocol/server-everything streamableHttp`), which needs Node and the network.

The gate also runs the `events-*` scenarios of the [MCP conformance suite](https://github.com/modelcontextprotocol/conformance) against `/mcp`:

```sh
cargo xtask mcp-conformance
```

The suite is pinned to a commit in tools/xtask, and the first run gets and builds it in .mcp-conformance. It fails what it can't check, and says "Not testable". Those are in conformance/mcp-expected-failures.yml, each with why. Any other failure fails the command, and so does a listed one that now passes. Fix a failure that's ours rather than listing it.

## SDKs and workers

```sh
cargo xtask sdks               # every suite; `ts`, `python`, `langgraph`, `codex`, `claude`, `pi`, `live-agents`, `board` or `worker-agent` runs one
```

Each test gets a server on its own fresh log. The TypeScript SDK's suite also opens a page in Chrome, or in the browser that `CHROME` names, and leaves that out if there's none. The Python packages are one uv workspace: they share uv.lock, .venv, and the tools and settings in the root pyproject.toml. The TypeScript ones are one pnpm workspace, built in the order they depend on each other and installed without their harnesses' binaries. Before its tests, each TypeScript package is checked with oxfmt and oxlint: `pnpm exec oxlint --fix sdks workers examples` and then `pnpm exec oxfmt sdks workers examples` fix what they can, imports included. The LangGraph worker's suite runs against a stand-in for a deployment, and the Codex and Claude ones replay transcripts recorded from the real binaries. After changing one of these workers, run its suite against the real harness, as workers/*/AGENTS.md says. For Codex and Claude, that also records the transcripts again.

## Docs site

```sh
pnpm --filter @switchboard/www install
pnpm --filter @switchboard/www dev            # http://localhost:4321/switchboard/, reloads as docs/ changes
cargo xtask site                              # what the gate runs: format, lint, types, build, links
```

sites/www publishes docs/spec.md and the pages in docs/guide, docs/reference, docs/workers and docs/cli. A new page is a Markdown file with a `title` and a `description`, plus a line in sites/www/src/lib/navigation.ts. Link to other files by relative path, so links work on GitHub too: the build points them at pages, or at GitHub for files that aren't published. The homepage's examples are listed in sites/www/src/data/examples.ts, which names SQL blocks in docs/ by their title. In a component, `siteUrl` in sites/www/src/lib/links.ts adds the path the site is served under. Each push to main deploys it to https://hntrl.github.io/switchboard/.

Every `sql` block in docs/spec.md, skills/switchboard/SKILL.md and the site's pages must parse, which the dialect's drift test checks. A page's `sql` blocks run in order on a fresh log, with the workers' target types already there. A fence can have a title (`sql title="…"`), and `sql error` marks a statement that must not parse.

`swb docs` bundles the same pages, and skills/switchboard/SKILL.md ends with a list of them. The worker agent has a copy of that skill. After adding, renaming or removing a page, or editing the skill, write both again:

```sh
UPDATE_SKILL=1 cargo test -p switchboard-cli
```

## Finish gate

```sh
cargo xtask gate
```

In order: `cargo fmt --check`, clippy on all targets with `-D warnings`, `cargo xtask boundaries`, `cargo deny check`, `cargo test --workspace` with `INSTA_UPDATE=no`, then `cargo xtask mcp-conformance`, `cargo xtask sdks` and `cargo xtask site`. Snapshots, drift and conformance all run inside the tests, and what runs after them needs Node 22.23.4 or newer, pnpm and uv. Run it once at the end. CI runs the same command.

## Randomized suites

**Differential.** Generated logs and queries run on the store and on the reference interpreter (reference/), which must agree. The gate runs the same 20 seeds each time, and `SWITCHBOARD_CASES=<n>` runs that many new ones instead. A failure prints the statements and `SWITCHBOARD_SEED=<n>`; replay it with `cargo xtask repro <n>`. After changing the compiler, the store or the binder, run new ones:

```sh
SWITCHBOARD_CASES=500 cargo test -p switchboard-conformance --test differential -- --nocapture
```

**Lease faults.** Workers that die, stall, and ack late consume a subscription while the server crashes and leases run out. The checker then reads the log and what was delivered: each key in order, one holder at a time, nothing lost. The gate runs three fixed seeds, which fix the faults but not how the tasks interleave. It takes the same variables, and `cargo xtask repro` replays it. Run new seeds after changing leases or the worker protocol:

```sh
SWITCHBOARD_CASES=30 cargo test -p switchboard-conformance --test leases -- --nocapture
```

**Properties.** crates/dialect/tests/properties.rs checks that printed statements parse back and that no text panics. proptest shrinks a failure and saves it beside the test; commit that file.

**Fuzzing.** The same property under cargo-fuzz, which needs nightly. It isn't part of the gate.

```sh
cd crates/dialect && cargo +nightly fuzz run parse
```

## Evals

evals/ asks an agent to write the dialect from SKILL.md alone, runs its SQL, and grades the result. The agent is any command that reads a prompt on stdin. The gate only checks that the tasks can be done.

```sh
cargo run -p switchboard-evals -- claude -p
```

## Running it

```sh
cargo run -p switchboard-server            # http://127.0.0.1:7922/mcp
```

It keeps its log where an installed one would, so give it `--data-dir` to try something on another. Point an MCP client at the URL, with a `Switchboard-Caller` header to name the caller.

For attached MCP servers, `--public-url` is where the ones that deliver by webhook can reach `/webhooks/mcp`.
