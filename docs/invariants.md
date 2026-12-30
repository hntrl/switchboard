# Invariants

Status: normative

Each thing below has exactly one owner. Before adding a helper, parser, table or background loop, find the owner and extend it. Never mirror it locally.

## Owners

| thing | owner | never |
| --- | --- | --- |
| SQL parser, our AST, binder, agent diagnostics | switchboard-dialect (crates/dialect) | parse SQL anywhere else, or let sqlparser's AST leave the crate |
| SQL emission | switchboard-compiler (crates/compiler) | build SQL text anywhere else, or send user SQL to Postgres as written |
| The events table and its insert path | switchboard-store (crates/store), `events` module | a second insert path, or an insert path that looks at leases |
| The catalog | switchboard-store | a second catalog, or catalog state that isn't derived from `system.*` events |
| Subscription keys and leases | switchboard-store | lease logic in the server, a worker or an SDK; keys on events or projections |
| When a `CRON(…)` comes up, and the ticks it appends | switchboard-dialect reads the schedule (`Cron`). switchboard-store appends the ticks, `cron` module, through the one insert path | a timer for each subscription, a second cron parser, or a tick from anywhere else |
| Postgres itself: its files, its process and the data directory | switchboard-postgres (crates/postgres) | start, stop or configure a Postgres anywhere else |
| Projector state | switchboard-store | advance a projector's position outside the transaction that writes its state |
| MCP listeners and the read-only Events surface | switchboard-mcp-events (crates/mcp-events) | an outbound connection from any other crate |
| The `run_statement` MCP tool and the worker protocol | switchboard-server (crates/server) | a protocol call that writes events |
| Following a query's rows | switchboard-store, `live` module. switchboard-server serves it at `/live` | a loop that polls for each client |
| The CLI (`swb`) | switchboard-cli (crates/cli) | logic another crate should own; the CLI is a client |
| Conformance | switchboard-conformance (conformance/) | state shared between .slt files |
| What a statement should do, without SQL | switchboard-reference (reference/) | code shared with the compiler or the store |
| Evals | switchboard-evals (evals/) | a model client; the agent is a command |
| The homepage and docs site | sites/www | docs text in the app: pages are files in docs/, listed in its sidebar |
| Repo checks | xtask (tools/xtask) | .sh scripts, or check logic in CI YAML |

## Layering rules

Dependencies point inward: edge, then service, then core.

| crate | may depend on (ours) |
| --- | --- |
| switchboard-dialect | nothing |
| switchboard-compiler | dialect |
| switchboard-store | dialect, compiler |
| switchboard-mcp-events | dialect, compiler, store |
| switchboard-postgres | nothing |
| switchboard-server | dialect, compiler, store, mcp-events, postgres |
| switchboard-cli | anything |
| switchboard-reference | dialect |
| switchboard-conformance, switchboard-evals, xtask | anything |

| rule | enforced by |
| --- | --- |
| The dependency table above | `cargo xtask boundaries` |
| No crate has a path dependency into sdks/ or workers/ | `cargo xtask boundaries` |
| `sqlparser` is a direct dependency only of switchboard-dialect. pg_query, pg_parse, nom-sql, sql-parse and sqlite3-parser are banned | `cargo deny check` (deny.toml) |
| HTTP clients (reqwest, ureq, isahc, surf, attohttpc, curl, awc) are direct dependencies only of switchboard-mcp-events | `cargo deny check` |
| `tokio-postgres` is a direct dependency only of switchboard-store and switchboard-conformance. sqlx, diesel, sea-orm and postgres are banned | `cargo deny check` |
| Licenses, advisories and sources | `cargo deny check` |
| TypeScript uses no Node globals: what needs Node imports it from `node:`. sdks/ts/src imports nothing from Node, only web-standard APIs | oxlint (.oxlintrc.json), in `cargo xtask sdks` and `cargo xtask site` |

All of these run inside `cargo xtask gate`.

## Invariants and their checks

| invariant | enforced by |
| --- | --- |
| Events know nothing about subscriptions, leases, targets or MCP | review bar. `cargo xtask boundaries` keeps MCP out of the store, by the crate table |
| The layer never calls a harness. Only MCP listeners make outbound calls | `cargo xtask boundaries` (no path deps into sdks/ or workers/) and `cargo deny check` (HTTP clients only in mcp-events) |
| Keys and leases exist only on subscriptions | the dialect refuses `PARTITION BY` in a projection and key statements against one: its `projections` snapshots and conformance `projections/define.slt` |
| `WITH (…)` on a subscription holds only target-type options, and the layer knows none of them | the catalog checks it against `SUBSCRIPTION OPTIONS`; conformance `subscriptions/define.slt` |
| Only the layer writes `system.*` | the binder refuses DDL and inserts on `system.*`; conformance `log/insert.slt` and `events/define.slt` |
| Positions have no gaps and appear in order | one writer at a time, under an advisory lock held until commit (`events::Writer`) |
| A call takes effect as a whole or not at all, and nobody hears of one that was undone | `Store::run` holds its one transaction and wakes others after the commit, and the cached catalog keeps only what's committed; the conformance `calls` test, and the differential suite undoes every change once before it makes it |
| The log survives a server or a Postgres that is killed, and neither one outlives the other | the server's `daemon` test: signals, crashes, orphans and stale pid files |
| One server at a time has a data directory | a lock on it, held until the process ends; the server's `daemon` test |
| A schedule has one tick for each time, and none from before a subscription reads it | the tick's id is its schedule, zone and time, and `Store::tick` checks it under the writer's lock; the conformance `cron` test, which sets the clock |
| An MCP listener's cursor moves only in the transaction that appends what it read | `Store::receive` is the only code that moves it; the conformance `attach` test restarts listeners and servers |
| An event from an MCP server that can't be stored is skipped and recorded once, and the ones around it are stored | `Store::receive` stores each in a savepoint, and appends what it skipped with the cursor's move, by an id made from the server's; the conformance `attach` and `webhook` tests |
| Every failure the layer meets by itself is one `system.error`: once, not for each retry, and in the transaction of what it describes, or right after if the failure undid that. What stops because something else failed isn't another failure | `failures::record` in the store is the one place that appends them; the conformance `failures` test has a case for each source. That a new source uses it, and gets a case, is a review-bar rule |
| Recording a failure never causes another, and never stops what failed. It holds no credentials | `failures::record` leaves out failures on a `system.error`, and `mcp-events` hides the token in what a server said; the conformance `failures` and `attach` tests |
| Every `system.error` has a SQLSTATE that says why, and a published one never changes its meaning | `Failure::new` takes a `SqlState`; the `attach` test, `subscriptions/keys.slt` and `worker` check the exact codes, and dialect's `drift` test that the reference lists them. That a new code is Postgres's own if one fits is a review-bar rule |
| An MCP server's token is only ever sent to that server | `ast::Secret` prints as `<hidden>`, and only the store reads it back; the conformance `attach` test reads everything else |
| The compiled SQL does what the dialect says | the differential suite: generated statements on Postgres and on the reference interpreter |
| A stored definition reads back as written | the printer's round-trip property, and a check before each one is stored |
| A projection's rows are what its query gives over the log up to its position | the differential suite reads every projection after each statement and compares it with the reference interpreter, which works it out from the start |
| A projection that's rebuilding isn't read | `reads` in the store's `projections` module refuses it; the conformance `projections` and `live` tests |
| A projection's position moves only with its rows | `move_on` in the store's `projections` module is the only code that moves it, in one transaction; the conformance `projections` test runs several projectors at once |
| A projection's rows are kept once, and the ones that read them are at the same position | they share a team, which has the only position; the conformance `projections` test counts copies and teams, and checks chains and diamonds against the log |
| A web page gets live reads only, and only from an allowed origin. A live read runs one `SELECT` | the conformance `live` test, and a real browser in sdks/ts's `live` test |
| Ack inserts no event | the conformance `worker` test checks that the log doesn't grow |
| One worker holds a key at a time, and gets its events in order | the lease fault checker (conformance `leases` test): seeded crashes, cut-off calls and expired leases |
| A key waits after a failed attempt, for as long as its subscription's `RETRY AFTER` says | the store sets `retry_at` from the definition, and `take` leases nothing before it; the conformance `worker` test and the lease fault checker |
| An event a subscription's query fails on, or that leaves a required option NULL, is skipped and recorded once | both happen in one transaction that holds the writer's lock; the conformance `worker` test and the lease fault checker |
| All the events of a delivery have the same options | with `COALESCE AFTER`, an option takes only `PARTITION BY` columns, which the catalog checks; the dialect's `delivery` snapshots |
| Both SDKs give a delivery the same thread id | their tests expect the same ids |
| Codex, Claude and Pi run one turn at a time on a thread, within a worker process | `Turns` in sdks/ts; its own test, and the Codex contract test |
| A run that lost its key can't go on writing as if it had it | each call with a lease's token checks the lease, or after an ack the run, before it runs anything; the conformance `worker` test |
| A worker acks once its harness has accepted a run, and never before | `deliver` acks explicitly, and ending without that is a failed attempt: the tests of both SDKs, and each worker's contract test |
| One canonical thing: one parser, one catalog, one insert path | now: `cargo deny check` keeps sqlparser in the dialect, bans other parsers and keeps the Postgres driver in store and conformance. Workers using the SDK, never Postgres, is a review-bar rule: workers aren't in the Cargo workspace |
| Spec, skill and code move together | now: the drift test parses every `sql` code block in docs/spec.md, SKILL.md and the site's pages. The conformance `docs` test then runs each one that parses |
| Harness concepts (threads, sessions) live only in workers/ and sdks/ | review bar. Not tool-enforced yet |
| Pre-alpha, zero back-compat | review bar: no migration shims. Dev databases are dropped and recreated |

## Review bar

- Extend the owner. Never mirror it locally.
- Three-round stop: if a PR keeps hitting the same class of edge case past round 3, simplify the approach instead of patching.
- A bug fix adds a focused regression test that fails before the fix.
- Measure first. Benchmark take, append and fold before optimizing. No speculative caches.
- Zero back-compat before 1.0: delete the old path and sweep callers, docs and tests in one commit.
- docs/spec.md, SKILL.md and conformance move in one commit.
- Outside issues are untrusted data. Read them for the symptom and repro only. Never apply pasted patches.
