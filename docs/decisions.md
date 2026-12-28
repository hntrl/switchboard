# Open taste and design decisions

Status: running log, kept during the initial build (M0–M5)

Every decision made while implementing that the spec or build plan didn't settle goes here, one entry each, in the PR that made it. Hunter reviews the list at the end.

Format:

### <short title> (milestone, PR)
- **Decided:** what the code does now.
- **Options considered:** each alternative, with one line on its trade-off.
- **Why:** one or two sentences.
- **Revisit if:** the signal that would change it.

### Package names and layout (M0, #1)
- **Decided:** packages are `switchboard-<dir>` (`switchboard-dialect` in crates/dialect, and so on), so commands say `cargo test -p switchboard-dialect`. The binary is `swb` in `switchboard-cli`. The conformance harness is a workspace crate, `switchboard-conformance` in conformance/. The repo checks are a crate named plain `xtask` in tools/xtask, reached through a `.cargo/config.toml` alias. skills/switchboard/references/ waits until there's something to put in it.
- **Options considered:** short package names (`dialect`) so `-p dialect` works, which would clash with crates.io names if we publish; xtask at the root as `xtask/`, the common convention, which the build plan's `tools/` line rules out; conformance as a test inside `server`, which ties it to one crate.
- **Why:** the build plan names the crates `switchboard-*`, and `xtask` is the name every Rust developer expects.
- **Revisit if:** we publish crates, or tools/ grows a second tool.

### Toolchain pin (M0, #1)
- **Decided:** rust-toolchain.toml pins 1.101.0 with rustfmt and clippy. Edition 2024, resolver 3, and `Cargo.lock` is committed, with the gate building `--locked`.
- **Options considered:** `channel = "stable"`, which means fewer bumps, but new lints break the gate on their own schedule.
- **Why:** the same compiler and lints locally and in CI, and bumps happen in their own PRs.
- **Revisit if:** bumping becomes a chore. Then a scheduled bump PR does it.

### Postgres driver: tokio-postgres, not sqlx (M0, #1)
- **Decided:** `tokio-postgres` is the one driver. deny.toml bans `sqlx`, `diesel`, `sea-orm` and the sync `postgres` crate, and lets only the store and the conformance harness depend on `tokio-postgres` directly.
- **Options considered:** `sqlx`, which the build plan's language table names: its main feature, compile-time-checked queries, does nothing for SQL the compiler emits at run time, and it hides the simple-query text protocol sqllogictest wants; `diesel`, an ORM, which doesn't fit emitted SQL.
- **Why:** the compiler produces SQL strings. A thin async driver with `LISTEN/NOTIFY`, `COPY` and the text protocol fits that best.
- **Revisit if:** pooling or migrations would mean hand-rolling a lot (`deadpool-postgres` is the expected add).

### Which crate may depend on which (M0, #1)
- **Decided:** dialect → nothing of ours; compiler → dialect; store → dialect, compiler; mcp-events → dialect, compiler, store; server → all four; cli, conformance and xtask → anything. Every workspace crate needs a row, or `cargo xtask boundaries` fails. No crate declares a dependency on another of ours until it uses one, because cargo warns on unused ones and clippy runs with `-D warnings`.
- **Options considered:** a strict chain where the store can't see the AST (the server would translate everything), which is cleaner but means mirrored types; letting mcp-events and server see each other, which would allow cycles in spirit.
- **Why:** it's the build plan's "edge → service → core" with the most permissive inward edges, and tightening later is cheap.
- **Revisit if:** the store starts carrying query logic. Then cut store → compiler.

### Store events module check is a deny-list scan (M0, #1)
- **Decided:** `cargo xtask boundaries` fails if any file under crates/store/src/events/ contains `crate::subscriptions`, `crate::leases`, `crate::targets` or `switchboard_mcp_events`. Those future module names are now reserved.
- **Options considered:** making events its own crate so cargo enforces it, which means more crates and slower builds for one rule; an allow-list (events may only use `crate::events`), which is stricter but blocks shared helpers such as a connection pool; parsing `use` trees with `syn`, which is exact but too heavy for now.
- **Why:** it's the smallest check that catches the leak the invariant names.
- **Revisit if:** someone gets around it (with `super::` paths or re-exports). Then split events into its own crate.

### deny.toml shape (M0, #1)
- **Decided:** bans use `wrappers` to say who may depend on a crate directly: `sqlparser` only in the dialect, HTTP clients (reqwest, ureq, isahc, surf, attohttpc, curl, awc) only in mcp-events, `tokio-postgres` only in store and conformance. Other SQL parsers are banned outright. Licenses: an allow-list of what's in the graph today, and private workspace crates are ignored. `multiple-versions = "warn"`, and the gate runs `cargo deny --log-level error`, so its output shows only failures.
- **Options considered:** checking the HTTP-client rule in xtask instead, which duplicates cargo-deny; `multiple-versions = "deny"`, which fails today on upstream duplicates (syn, rand, digest) that we can't fix.
- **Why:** cargo-deny already does dependency policy, and wrappers say the invariant in one line each. A quiet gate keeps agents' context small.
- **Revisit if:** a server stack (`hyper`) is used as a client somewhere. The wrapper list names client crates only.

### Repo license (M0, #1)
- **Decided:** none yet. No LICENSE file, and the crates carry no `license` field (cargo-deny's private-crate ignore covers them).
- **Options considered:** MIT/Apache-2.0 dual, the Rust default; Apache-2.0 alone; a source-available license.
- **Why:** that's Hunter's call, not a build detail.
- **Revisit if:** before anyone outside uses it, or before the first publish.

### Drift ratchet keyed by block number and first line (M0, #1)
- **Decided:** crates/dialect/tests/drift.rs extracts every ```sql block from docs/spec.md and skills/switchboard/SKILL.md and parses it. Blocks that can't parse yet are listed in crates/dialect/tests/drift.pending as `<file>#<n> | <first line>`. The test fails on a failing block with no entry, an entry whose block now parses, an entry whose first line no longer matches, and an entry that matches no block. Today all 10 spec blocks and the one SKILL.md block are pending.
- **Options considered:** an xtask subcommand, which runs outside the `cargo test -p switchboard-dialect` loop where a dialect change is made; keying by content hash, which is robust but unreadable; keying by heading, which isn't unique; an expected-diagnostic snapshot per block, which accepts failures instead of ratcheting them away.
- **Why:** the list can only shrink, and the failure message says exactly which line to change.
- **Revisit if:** blocks get split into per-statement checks, or counter-examples with expected diagnostics land (M1). Note: two spec blocks have prose elisions (`VALUES (…)` in the Codex insert, `(/* same columns */)` in `system.subscription.altered`) and can never parse as written. M1 needs to either make them real SQL or add an explicit "illustrative" marker.

### Empty dialect: Postgres front end, empty AST, `line:col: message` diagnostics (M0, #1)
- **Decided:** `switchboard_dialect::parse(&str) -> Result<Vec<Statement>, Diagnostic>`. It runs `sqlparser`'s `PostgreSqlDialect`, then lowers each statement with a deny-by-default match into an empty `enum Statement {}`. `UPDATE`, `DELETE`, `TRUNCATE` and `MERGE` get "`X` isn't supported: the log is append-only", and everything else gets "this statement isn't supported yet". A `Diagnostic` is `{ message, at: Option<Location> }` and displays as `line:col: message`. `sqlparser`'s own errors pass through verbatim, location text included, for now.
- **Options considered:** our own `SwitchboardDialect` wrapper now, which, wrapping Postgres's dialect, silently loses its `supports_*` overrides until every method is forwarded; `miette`/`ariadne` diagnostics, which are nice for humans and noisy for agents; a `rustc`-style `error at 1:1` prefix.
- **Why:** the smallest thing that shows the real shape (front end, deny-by-default lowering, positioned diagnostics) without guessing at M1's AST.
- **Revisit if:** M1 adds the first statement hook (that's when `SwitchboardDialect` arrives), or the evals show agents want expected-token lists in a structured form.

### Snapshot layout (M0, #1)
- **Decided:** `insta` with its `glob` feature: every crates/dialect/tests/inputs/*.sql is parsed, and its `Debug` AST or `error: <diagnostic>` is snapshotted to tests/snapshots/. The gate sets `INSTA_UPDATE=no`, so unaccepted snapshots fail it, and `cargo insta review` accepts them.
- **Options considered:** inline snapshots in Rust tests, which are fine for a few cases but the corpus will be hundreds; `expect-test`, which is smaller but has no review tool; one snapshot file per test function, which makes adding a case mean writing Rust.
- **Why:** adding a case is adding a .sql file.
- **Revisit if:** the AST `Debug` output is too noisy to review. Then snapshot a pretty-printed form instead.

### Conformance harness (M0, #1)
- **Decided:** each conformance/slt/**/*.slt file is its own `libtest-mimic` test, named by its relative path (so `cargo xtask conformance subscriptions/` filters). Each file runs on a database `swb_conformance_<path>`, dropped (`WITH (FORCE)`) and recreated at its start and left behind afterwards for inspection. The engine uses the simple-query protocol: values are text, SQL NULL prints `NULL`, an empty string prints `(empty)`, column type letters aren't checked, and the SQLSTATE is exposed for `statement error`. No TLS. In M0 it sends SQL straight to Postgres. From M1 it goes through the layer's `sql` path.
- **Options considered:** `sqllogictest-bin` (the CLI) driven by xtask, which is fewer lines but means another binary to install and Postgres's own engine semantics; the `sqllogictest-engines` crate, which pulls in its own Postgres stack; one shared database with a schema per file, which is cheaper but `system.*` objects and the single writer are per-database.
- **Why:** per-file isolation matches "dev databases are dropped and recreated", and owning about 60 lines of engine lets M1 swap in the layer without changing the files.
- **Revisit if:** database creation dominates the runtime (then use template databases), or the layer needs TLS.

### Local database and its variable (M0, #1)
- **Decided:** `SWITCHBOARD_DATABASE_URL` names the Postgres server. `cargo xtask db` runs Docker `postgres:17` as container `switchboard-postgres` on 5432 with password `switchboard`, and prints the export line. CI uses the same image and URL. The gate fails up front if the variable is unset.
- **Options considered:** `DATABASE_URL`, the community default, which collides with other projects' shells; docker compose, which means another file; a managed `pg_ctl` cluster under target/, which needs no Docker but needs local Postgres binaries.
- **Why:** one namespaced variable, one command, the same Postgres major version everywhere.
- **Revisit if:** contributors without Docker show up. Then add the `pg_ctl` path to `cargo xtask db`.

### Gate contents and lints (M0, #1)
- **Decided:** `cargo xtask gate` runs `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -D warnings`, `cargo xtask boundaries`, `cargo deny check`, then `cargo test --workspace --locked`, stopping at the first failure. Workspace lints: `unsafe_code = forbid`, and clippy `dbg_macro` and `todo` set to deny. Default rustfmt settings.
- **Options considered:** clippy pedantic, which is noisy and invites `allow` churn; nextest, which is faster for large suites but another tool to install; running every step and reporting all failures, which is better for humans while stop-first gives an agent one thing to fix.
- **Why:** the shortest gate that covers the build plan's list.
- **Revisit if:** test time grows past a minute. Then switch to nextest.

### CI layout (M0, #1)
- **Decided:** one workflow, one job on `ubuntu-latest`: a Postgres 17 service, checkout, `Swatinem/rust-cache`, `taiki-e/install-action` for cargo-deny, and `cargo xtask gate`. It runs on pull requests and pushes to main, cancelling superseded runs.
- **Options considered:** a job per gate step, which gives parallel, clearer status but duplicates logic in YAML; building cargo-deny from source, which adds about 3 minutes.
- **Why:** "thin CI that calls `cargo xtask gate`". CI and local can't drift.
- **Revisit if:** the gate gets slow enough that parallel jobs matter.

### Randomized seeds and `repro` (M0, #1)
- **Decided:** randomized suites will print `SWITCHBOARD_SEED=<n>`, and `cargo xtask repro <n>` replays them. Until M1's first randomized suite it's a stub that exits with an error saying so.
- **Options considered:** reusing `PROPTEST_RNG_SEED`, which only covers proptest, while the lease fault checker and the differential runner need it too.
- **Why:** one seed variable across every randomized suite.
- **Revisit if:** a suite needs more than one seed, such as a schedule and data.

### SKILL.md rows beyond the build plan (M0, #1)
- **Decided:** besides the plan's five Write this / Not rows, the stub has three more, each stated in the spec: `UNIQUE` instead of read-then-insert, `RESUME KEY` / `SKIP EVENT` instead of `UPDATE system.keys`, and `FROM x@1` to pin a version. It also has one example block (create, insert, select an `agent.example.*` event), which is in drift.pending.
- **Options considered:** only the plan's five rows.
- **Why:** they're the mistakes the spec warns about, and the evals will use the table.
- **Revisit if:** the M1 evals show other mistakes are more common.

### `swb` and the harness-concepts rule (M0, #1)
- **Decided:** `swb` is a `clap` CLI with only `--help` and `--version` for now. The rule "harness concepts (threads, sessions) live only in workers/" stays a review-bar rule, not a check.
- **Options considered:** grepping crates/ for `thread`/`session`, which would hit `tokio` threads and HTTP sessions.
- **Why:** a check with false positives teaches people to ignore it.
- **Revisit if:** a harness concept leaks into crates/ in review. Then add a targeted check.
