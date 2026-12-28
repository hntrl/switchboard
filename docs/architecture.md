# Switchboard architecture

How docs/spec.md is built. The spec is normative; this page explains where each part of it lives.

## Components

- **Core (pure and storage):** `switchboard-dialect` (sqlparser-rs dialect, typed AST, agent-facing diagnostics, binder; no IO), `switchboard-compiler` (AST to Postgres SQL: event views with upcasts, prefix unions, AS OF filters, subscription predicates, projection fold plans), `switchboard-store` (schema, the single-writer insert path, catalog folding, leases, listener cursors, projection state).
- **Service:** `switchboard-server`, one static binary: the `sql` MCP tool, the worker protocol, the read-only MCP Events surface, MCP server listeners, projectors, the lease reaper. `switchboard-mcp-events` is the only crate with an HTTP client.
- **Edge (dials in):** thin worker SDKs (`sdks/ts`, `sdks/python`), the workers (`workers/langgraph` in Python, `workers/codex` and `workers/claude` in TypeScript), and the `swb` CLI.

Dependencies only point inward: edge → service → core. `dialect` imports nothing of ours, and no core package imports a worker or knows about threads or sessions.

### How each part of the spec is built

| spec part | built as |
| --- | --- |
| Log and `_position` | one `events` table (`position bigint`, `event`, `version`, `id`, `data jsonb`, system columns), appended by one writer, so positions have no gaps or reordering |
| `EVENT` and versions | each version is a typed view over `events`. `UPCAST` compiles to the view for the older version, and `x@1` picks a specific view |
| `UNIQUE` | a partial unique index per event type on the `data` expressions |
| `SELECT`, unions, `AS OF POSITION` | compiled to Postgres SQL over the views, with `_position <= n` for as-of reads on events |
| `ATTACH MCP SERVER` | our own SEP-3415 client (`events/list`, poll, stream, webhook receiver). Its cursor is written in the same transaction as each appended batch |
| Read-only MCP Events surface | our own `events/list`, `events/poll` and `events/stream` handlers over the log, checked against the MCP conformance Events suite |
| Subscriptions and leases | a `subscription_keys` table. `take` is `SELECT … FOR UPDATE SKIP LOCKED` on the head event of each unleased key |
| Worker protocol | JSON-RPC over HTTP on the service (`subscriptions/take`, `/ack`, `/extend`, `/release`), with long-polling `take` |
| Catalog events and live tails | catalog DDL inserts `system.*` events. Tails use `LISTEN/NOTIFY` plus position catch-up |
| Projections | a projector per projection, applying compiled fold plans in batches and advancing its position in the same transaction. Rebuilds run blue/green |

## Parser

The front end is `sqlparser-rs` with a custom `Dialect`. It is the SQL parser the Rust ecosystem shares (DataFusion and the engines built on it), and streaming databases with statements like ours have started from it.

- **Extend before forking.** A custom `Dialect` uses `parse_statement` for our statements (`CREATE EVENT`, `ATTACH MCP SERVER`, `CREATE SUBSCRIPTION … DELIVER TO`, `CREATE TARGET TYPE`, `CREATE PROJECTION`). The prefix and infix hooks handle our expression additions. `SELECT`, joins, expressions and windows come for free. We'd fork, as RisingWave and Materialize did, only if a hook can't reach something, such as `AS OF POSITION` or `WINDOW SESSION` placement.
- **Single source of truth.** `docs/spec.md` carries a normative EBNF of our additions. A corpus test makes every statement in the spec and `SKILL.md` parse, and makes every listed counter-example fail with its documented diagnostic.
- **Diagnostics for agents** are our own layer on top of `sqlparser`'s errors: spans, expected tokens, and a "did you mean" table built from the `SKILL.md` "Not" column (`KEY BY` → `PARTITION BY`). The evals measure them.

## A narrow language, not all of SQL

We don't want all of SQL. `sqlparser` parses a superset of every dialect, and that's fine, because **it's only the front end**. The language is our own typed AST. Lowering from `sqlparser`'s AST into ours is a deny-by-default match: any node kind we don't support fails with a diagnostic naming the construct ("`UPDATE` isn't supported: the log is append-only"). `sqlparser`'s own `Dialect` flags turn off a little syntax at parse time, but they're partial, so the allowlist lives in the lowering, where it's checked exhaustively.

| in | out |
| --- | --- |
| our statements: `CREATE / ALTER / DROP EVENT`, `SUBSCRIPTION`, `TARGET TYPE`, `TARGET`, `PROJECTION`, `AGGREGATE`, `ATTACH / DETACH MCP SERVER`, `RESUME KEY`, `SKIP EVENT`, `SHOW` | `UPDATE`, `DELETE`, `TRUNCATE`, `MERGE`: the log is append-only |
| `INSERT INTO <event> … VALUES …`, plus `IN RESPONSE TO` | `CREATE / ALTER TABLE`, `CREATE VIEW`, `CREATE INDEX`, and every other Postgres DDL |
| `SELECT` over events, `log`, prefixes and projections: `WHERE`, `GROUP BY` with an aggregate allowlist, inner and left equi-joins, `ORDER BY`, `LIMIT`, `AS OF POSITION`, `WITH (MIN_POSITION)` | CTEs, set operations, `OVER (…)` window functions, and subqueries other than `EXISTS` (each comes back only when a spec example needs it) |
| expressions: literals, columns, comparisons, boolean logic, `IN`, `IS NULL`, arithmetic, `->` / `->>`, `CASE`, and a function allowlist | arbitrary function calls, `COPY`, transactions, `SET`, roles and grants |

Two consequences:

- **No user SQL ever reaches Postgres as written.** The compiler emits SQL only from our AST, so the allowlist is also the security boundary.
- **The subset grows only through the spec.** Adding a construct means adding it to the spec's EBNF, to `SKILL.md`, and to the conformance corpus in the same commit. `sqlparser` is pinned to one version and upgraded deliberately, because its AST changes between releases.

## Repository

```text
switchboard/
  AGENTS.md                      # <= 8 KiB router + invariants
  skills/switchboard/
    SKILL.md                     # how to WRITE the dialect: "Write this / Not" table
    references/                  # statements, system objects, worker SDK
  docs/
    spec.md                      # the spec plus EBNF of our statements. Status: normative
    architecture.md              # this page
    invariants.md                # owners table, layering rules, review bar. Status: normative
    workflow.md                  # inner loop, finish gate, local Postgres
  Cargo.toml                     # workspace
  crates/{dialect,compiler,store,mcp-events,server,cli}/
  sdks/{ts,python}/              # thin worker SDKs (protocol client only)
  workers/{langgraph,codex,claude}/   # harness-native languages, each with its own AGENTS.md
  conformance/                   # sqllogictest files on real Postgres, lease fault scenarios
  reference/                     # in-memory reference interpreter of our AST
  evals/                         # agents writing dialect statements from SKILL.md alone
  tools/                         # repo checks, written in Rust (xtask)
  .github/                       # thin CI that calls `cargo xtask gate`, plus the PR template
```

## Test suites

Each suite is part of the codebase it covers. `AGENTS.md` asks contributors to run the suites that reach a change.

| suite | what it checks |
| --- | --- |
| dialect snapshots (`insta`) | statement → our AST plus diagnostics, and AST → emitted SQL |
| parser properties and fuzzing (`proptest`, `cargo-fuzz`) | no panics, and printing then re-parsing gives the same AST |
| reference interpreter plus differential runner (`reference/`) | an in-memory interpreter of our AST agrees with Postgres running the compiled SQL, over generated logs and queries |
| conformance (`sqllogictest` on real Postgres) | the system matches the spec end to end. Every SQL block in `docs/spec.md` and `SKILL.md` is extracted into it |
| lease fault checker | per-key order, one holder per key, at-least-once delivery, and no lost or duplicated appends, under killed workers, server crashes and expired leases |
| MCP Events conformance | our listener against the `everything` server, and our read-only surface against the MCP conformance Events suite |
| worker contract suites | each worker against recorded harness behavior, with live harness runs opt-in |
| agent evals | agents writing correct statements from `SKILL.md` alone, tracked in LangSmith |

Every randomized suite prints its seed, and `cargo xtask repro <seed>` replays it.

