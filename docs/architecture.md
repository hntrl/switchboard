# Switchboard architecture

How docs/spec.md is built. The spec is normative; this page explains where each part of it lives.

## Components

- **Core (pure and storage):** `switchboard-dialect` (sqlparser-rs dialect, typed AST, agent-facing diagnostics, binder; no IO), `switchboard-compiler` (AST to Postgres SQL: event views with upcasts, prefix unions, AS OF filters, subscription predicates, projection fold plans), `switchboard-store` (schema, the single-writer insert path, catalog folding, leases, listener cursors, projection state). `switchboard-postgres` carries the Postgres 17 that all of this runs on, and starts and stops it.
- **Service:** `switchboard-server`, one binary with its Postgres inside: the `run_statement` MCP tool, the worker protocol, the read-only MCP Events surface, live reads, MCP server listeners, projectors, the lease reaper, the scheduler. `switchboard-mcp-events` is the only crate with an HTTP client.
- **Edge (dials in):** thin worker SDKs (`sdks/ts`, `sdks/python`), the workers (`workers/langgraph` in Python, `workers/codex`, `workers/claude` and `workers/pi` in TypeScript), and the `swb` CLI.

Dependencies only point inward: edge → service → core. `dialect` imports nothing of ours, and no core package imports a worker or knows about threads or sessions.

### The server and its Postgres

Postgres can't run inside another process, so the server runs it as a child, on a data directory that one server at a time owns.

- **Bundled.** The binary carries `postgres`, `initdb` and the libraries they load, from a pinned and checked archive. The first start unpacks them into the data directory, so it works offline and ignores any Postgres that's installed.
- **Private.** It listens on a Unix socket in the data directory, or on a free port of 127.0.0.1 with a generated password where a socket can't be made.
- **They stop together.** On SIGINT or SIGTERM the server finishes its calls, then stops Postgres. If the server is killed, a small shell process sees its pipe close and stops Postgres. If Postgres dies, the server exits with an error rather than go on without a log, and whatever runs it can start it again.
- **Starting again is the recovery.** The server stops a Postgres that was left running and sets aside a stale pid file. Postgres then replays its own log.

### How each part of the spec is built

| spec part | built as |
| --- | --- |
| Log and `_position` | one `events` table (`position bigint`, `event`, `version`, `id`, `data jsonb`, system columns), appended by one writer, so positions have no gaps or reordering |
| `EVENT` and versions | each version is a typed view over `events`. `UPCAST` compiles to the view for the older version, and `x@1` picks a specific view |
| `UNIQUE` | a partial unique index per event type on the `data` expressions |
| `SELECT`, unions, `AS OF POSITION` | compiled to Postgres SQL over the `events` table, with `_position <= n` for as-of reads. A projection as of `n` is its query worked out over those events |
| `ATTACH MCP SERVER` | our own SEP-3415 client (`events/list`, poll, stream, webhook receiver). Its cursor is written in the same transaction as each appended batch. It prefers push, then poll, then webhook |
| Read-only MCP Events surface | our own `events/list`, `events/poll` and `events/stream` handlers over the log. A stream wakes when this process appends, and checks for other processes' appends every second |
| Live reads | `GET /live`, as server-sent events. A read of projections waits for `Store::project` to move one, and any other for the log to grow, so nothing polls for each client. The projector's pass every second also finds what other processes did. Each client keeps its last result, and a new one is sent only if it differs |
| Subscriptions and leases | `subscription_events` queues each key's events, and `subscription_keys` holds its position and lease. `take` first queues what the subscription hasn't read, then leases free keys with `SELECT … FOR UPDATE SKIP LOCKED`. It works out the options that come from the event there too |
| Schedules | every second, `Store::tick` appends a `system.cron.ticked` for each live subscription's schedule that has come up. The tick's id is its schedule, zone and time, so a time is there once whoever looks. Defining a subscription appends what's due first, so it starts after that |
| Lease tokens | a random `token` on `subscription_keys`, set by `take` and separate from the lease's id. An ack moves it to `runs`, where it stays until the worker ends the run or stops extending it. On `/mcp` it says which run is asking, and gives no power over the lease |
| Worker protocol | JSON-RPC over HTTP on the service (`subscriptions/take`, `/ack`, `/extend`, `/release`), with long-polling `take`. The SDKs learn of new, changed and dropped subscriptions and targets from `events/stream`: one stream for each of the six event types, open before each read of the catalog. Nothing polls for them |
| Catalog events and live tails | catalog DDL inserts `system.*` events. Tails use `LISTEN/NOTIFY` plus position catch-up |
| Projections | the compiler turns a query into a plan: statements that bring its rows up to date with one event. A build in `projection_builds` keeps its plan, and `projection_rows` its rows. Builds that read each other's rows are a team in `projection_teams`, which has one position. `Store::project` runs up to 100 events through each team in one transaction, inputs first. A changed plan replaces the build with a new one, and reads are refused until that has got to the catalog event that started it. If the new one reads a projection that isn't rebuilding, it starts in a team of its own with a copy of that one. When it's as far as the original's team it joins that, and the copy goes, in one transaction. A group of events is stepped by each new one. A group of another projection's rows can't be, because those change and go, so it's folded again from its rows, which an index finds |

## Parser

The front end is `sqlparser-rs`, the SQL parser the Rust ecosystem shares.

- **Our dialect of it.** `Switchboard` implements `sqlparser`'s `Dialect`. It keeps every Postgres setting, and its `parse_statement` hook reads our statements into our own AST. A `sqlparser` upgrade means checking its list of settings again: a dialect that leaves one out gets `sqlparser`'s default, not Postgres's.
- **Its expressions, our clauses.** `sqlparser` tokenizes the text and parses expressions, orderings, values, names and types. The hook puts the clauses of `SELECT` and `INSERT` together itself, because ours come between the standard ones and `sqlparser` has no hook there: `a.b@1`, `a.*`, `AS OF POSITION`, `WITH (MIN_POSITION = …)`, `WINDOW SESSION` and `IN RESPONSE TO`. So an error can say what we'd accept instead of what Postgres would.
- **Single source of truth.** `docs/spec.md` carries a normative EBNF of our additions. A corpus test makes every statement in the spec, `SKILL.md` and the site's pages parse, and makes every listed counter-example fail with its documented diagnostic.
- **Diagnostics for agents** are our own layer on top of `sqlparser`'s errors: spans, expected tokens, and a "did you mean" table built from the `SKILL.md` "Not" column (`KEY BY` → `PARTITION BY`). The evals measure them.

## A narrow language, not all of SQL

We don't want all of SQL. `sqlparser` parses a superset of every dialect, and that's fine, because **it's only the front end**. The language is our own typed AST. Lowering from `sqlparser`'s AST into ours is a deny-by-default match: any node kind we don't support fails with a diagnostic naming the construct ("`UPDATE` isn't supported: the log is append-only"). `sqlparser`'s own `Dialect` flags turn off a little syntax at parse time, but they're partial, so the allowlist lives in the lowering, where it's checked exhaustively.

| in | out |
| --- | --- |
| our statements: `CREATE / ALTER / DROP EVENT`, `SUBSCRIPTION`, `TARGET TYPE`, `TARGET`, `PROJECTION`, `AGGREGATE`, `ATTACH / DETACH MCP SERVER`, `RESUME KEY`, `SKIP EVENT`, `SHOW` | `UPDATE`, `DELETE`, `TRUNCATE`, `MERGE`: the log is append-only |
| `INSERT INTO <event> … VALUES …`, plus `IN RESPONSE TO` | `CREATE / ALTER TABLE`, `CREATE VIEW`, `CREATE INDEX`, and every other Postgres DDL |
| `SELECT` over events, `log`, prefixes and projections: `DISTINCT`, `WHERE`, `GROUP BY` with an aggregate allowlist, `HAVING`, inner and left equi-joins, `ORDER BY`, `LIMIT`, `OFFSET`, `AS OF POSITION`, `WITH (MIN_POSITION)` | CTEs, set operations, `OVER (…)` window functions, and subqueries other than `EXISTS` (each comes back only when a spec example needs it) |
| expressions: literals, columns, comparisons, boolean logic, `IN`, `BETWEEN`, `LIKE`, `IS NULL`, arithmetic, `||`, `->` / `->>`, `CASE`, and a function allowlist | arbitrary function calls, `COPY`, transactions, `SET`, roles and grants |

Two consequences:

- **No user SQL ever reaches Postgres as written.** The compiler emits SQL only from our AST, so the allowlist is also the security boundary.
- **The subset grows only through the spec.** Adding a construct means adding it to the spec's EBNF, to `SKILL.md`, and to the conformance corpus in the same commit. `sqlparser` is pinned to one version and upgraded deliberately, because its AST changes between releases.

## Repository

```text
switchboard/
  AGENTS.md                      # <= 8 KiB router + invariants
  skills/switchboard/
    SKILL.md                     # how to WRITE the dialect: "Write this / Not" table
  docs/
    spec.md                      # the spec plus EBNF of our statements. Status: normative
    architecture.md              # this page
    invariants.md                # owners table, layering rules, review bar. Status: normative
    workflow.md                  # inner loop, finish gate, updating Postgres
    {guide,reference,workers,cli}/ # the docs site's pages, which explain the spec
  Cargo.toml                     # workspace
  crates/{dialect,compiler,store,postgres,mcp-events,server,cli}/
  sdks/{ts,python}/              # thin worker SDKs (protocol client only)
  workers/{langgraph,codex,claude,pi}/  # harness-native languages, each with its own AGENTS.md
  examples/                      # small apps on the SDKs, each written up in docs/guide
  sites/www/                     # the homepage and docs site (Astro), built from docs/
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
| conformance (`sqllogictest` on real Postgres) | the system matches the spec end to end. Every SQL block in `docs/spec.md`, `SKILL.md` and the site's pages is extracted into it |
| daemon | the server keeps its log through stops, kills and crashes, of itself and of its Postgres |
| lease fault checker | per-key order, one holder per key, at-least-once delivery, and no lost or duplicated appends, under killed workers, server crashes and expired leases |
| MCP Events conformance | one Switchboard attached to another, in the gate. The `everything` server and the MCP conformance Events suite run by hand (docs/workflow.md) |
| worker contract suites | each worker against recorded harness behavior, with live harness runs opt-in |
| agent evals | agents writing correct statements from `SKILL.md` alone, tracked in LangSmith |

Every randomized suite prints its seed, and `cargo xtask repro <seed>` replays it.

