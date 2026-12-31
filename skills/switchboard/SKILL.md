---
name: switchboard
description: "How to write Switchboard's SQL dialect: events, inserts, selects, MCP servers, subscriptions, targets, projections."
---

# Writing Switchboard SQL

One log, written with `INSERT` and read with `SELECT`. It looks like Postgres but it's a small
language of its own: if it isn't here, it probably isn't supported, and the error says what
to use instead.

You can send several statements at once, separated by `;`. Each sees what the ones before it did.
If one fails, none of them took effect, so fix it and send them all again.

## Write this / Not

| Write this | Not | Why |
| --- | --- | --- |
| `PARTITION BY call_id` | `KEY BY call_id` | `PARTITION BY` is the subscription's key |
| `COALESCE AFTER 5 SECONDS` as a clause | `COALESCE AFTER` inside `WITH (…)` | `WITH (…)` holds only the target type's `SUBSCRIPTION OPTIONS` |
| `DELIVER TO CURRENT` inside a leased run | a hard-coded thread or session id | the layer resolves the run's lease token to its own target, key and options |
| `INSERT INTO agent.<id>.<thing> …` for a result | waiting on a `delivery.completed` event | there's no result event. The agent writes what matters as its own events |
| `CREATE EVENT` before inserting | inserting into an undefined event | nothing is inferred from a first insert |
| `UNIQUE (…)` on the event definition | read, then insert if missing | when two writers race, the second insert fails and names the existing event |
| `FROM CRON('0 9 * * 1-5', 'America/Los_Angeles')` | an outside timer that inserts events | a subscription can start on a schedule of its own |
| `RESUME KEY` / `SKIP EVENT` | `UPDATE system.keys …` | the log is append-only, and `system.keys` is a read-only view |
| `FROM x@1` to pin a version | assuming `FROM x` returns events as written | `FROM x` reads the latest version and upcasts older events |
| `'5 minutes'` compared with a column | `INTERVAL '5 minutes'` | a string takes the type of what it's compared with |
| `FROM a.x, a.y` for both types' events | `UNION` | commas are a union with the columns both share |
| `FROM a.x l JOIN a.y r ON l.id = r.id` | `FROM a.x l, a.y r WHERE l.id = r.id` | a comma never joins |
| `ALTER MCP SERVER x REFRESH` | `ALTER EVENT x.…` | an attached server defines its own events |
| `WHERE _position > 1849302` for the next page | a growing `OFFSET` | results stop at 1000 rows and say `truncated` |
| `_recorded_at > '2026-01-31T09:30:00Z'` | `now()`, `random()` | a query gives the same result when it's read again |
| `LATEST_BY_POSITION(state)` | `LAST(state)`, or `OVER (…)` | it's the last value that isn't NULL, in log order |
| `GROUP BY` in a projection | `PARTITION BY` | only subscriptions have keys |
| a projection, and a query that reads it | a subquery, a second `JOIN` | one query does one step, and projections stack |

## Define an event

- The name needs a namespace. Yours is `agent.<id>.<thing>`.
- Types: `TEXT`, `INT`, `BIGINT`, `DOUBLE PRECISION`, `BOOLEAN`, `TIMESTAMPTZ`, `INTERVAL`,
  `JSONB`, and arrays such as `TEXT[]`.
- After the type: `NOT NULL`, `CHECK (…)`. After the columns: `UNIQUE (…)`. No `DEFAULT`.
- Names are lower case unless quoted. Columns can't start with `_`.

To change it, write out the whole next version. New nullable columns need nothing else.
Anything more needs an `UPCAST`, which says how to read the version before it:

```sql
CREATE EVENT agent.example.run_finished VERSION 1 (run TEXT NOT NULL, seconds INT);

ALTER EVENT agent.example.run_finished ADD VERSION 2 (
  run TEXT NOT NULL, minutes DOUBLE PRECISION, branch TEXT
) UPCAST FROM 1 AS SELECT *, seconds / 60.0 AS minutes;
```

`*` carries over the columns that kept their name and type. The rest are NULL unless named.
An `UPCAST` runs when an event is read. If it fails, or leaves a `NOT NULL` column NULL, the
read is an error with the event's position. `FROM x@1` still reads it. To check every stored
event, count the columns: `SELECT count(minutes) AS n FROM agent.example.run_finished`.

## Insert

- List the columns. Values are literals: strings, numbers, `TRUE`, `FALSE`, `NULL`, `ARRAY['a']`.
  Timestamps are strings like `'2026-01-31T09:30:00Z'`, and JSON is a string like `'{"a": 1}'`.
  Results print times and intervals as Postgres does: `2026-01-31 09:30:00+00`, `1 day 02:00:00`.
- To make a retry safe, set `_id` yourself. Inserting the same `_id` again adds nothing and
  returns the first event, marked `duplicate`.
- To say what caused it, put `IN RESPONSE TO ('<_id>')` before the columns.
- `_id` and `_occurred_at` are the only `_` columns you can set.

```sql
INSERT INTO agent.example.run_finished IN RESPONSE TO ('evt-1', 'evt-2')
  (_id, _occurred_at, run, minutes)
VALUES ('run-9', '2026-01-31T09:30:00Z', 'nightly', 1.5);
```

## Select

- `FROM x` is one type, `FROM x@1` pins a version, `FROM github.*` is every type under a
  prefix, and `FROM log` is every event.
- Every event has `_event`, `_version`, `_id`, `_position`, `_occurred_at`, `_recorded_at`,
  `_appended_by` and `_in_response_to`.
- `log` and unions also have `data`, the payload as JSON: `(data ->> 'number')::INT`.
- Rows come in `_position` order unless you say otherwise.
- Name every expression with `AS`.
- To compare: `=`, `<>`, `<`, `IN`, `BETWEEN`, `LIKE`, `ILIKE`, `IS NULL`. `||` joins text.
- The functions are `coalesce`, `nullif`, `greatest`, `least`, `lower`, `upper`, `length`, `trim`,
  `substring`, `round`, `jsonb_set` and `to_jsonb`. They take the plain form only: `trim(text)`,
  `round(number)`.
- `DISTINCT`, `HAVING` and `OFFSET` work when you read, but not in a projection or subscription.

```sql
SELECT _position, _event, coalesce(data ->> 'run', 'none') AS run
FROM log
WHERE _appended_by <> 'ci' AND (data ->> 'minutes')::DOUBLE PRECISION > 1
ORDER BY _position DESC
LIMIT 20;
```

Every failure Switchboard meets by itself is one `system.error` event: deliveries, projections, MCP
servers and its own jobs. To see what went wrong, or
to subscribe to it: `SELECT kind, name, outcome, code, error FROM system.error`. `code` is a Postgres
SQLSTATE, such as `22P02` for a bad cast. `swb docs read reference/system-objects#error-codes` lists them.

`SHOW EVENTS` lists the event types, each with its columns in `definition`.

To count or fold, use `GROUP BY` with `count`, `sum`, `min`, `max`, `latest_by_position`,
`collect_list` or `collect_set`. Name what you select: `*` doesn't go with `GROUP BY` or `JOIN`.

```sql
SELECT branch, count(*) AS runs, max(minutes) AS longest
FROM agent.example.run_finished
WHERE run NOT LIKE 'test-%'
GROUP BY branch
HAVING count(*) > 1
ORDER BY count(*) DESC;
```

## Attach an MCP server

One statement turns the event types an MCP Events server offers into events named
`<server>.<event>`, and appends each one as it happens, from now on:

```sql
ATTACH MCP SERVER pagerduty URL 'https://mcp.pagerduty.com'
  LISTEN incident.triggered (priority = 'P1'), incident.resolved;

SELECT event, status, error FROM system.mcp_servers WHERE server = 'pagerduty';
SELECT * FROM pagerduty.incident.triggered;
```

```sql
ALTER MCP SERVER pagerduty REFRESH;
DETACH MCP SERVER pagerduty;
```

- Without `LISTEN` it takes every type. The arguments are the server's own filters.
- Quote names that aren't lower case or have a hyphen: `LISTEN "clock-tick" ("everyNth" = 5)`.
- `REFRESH` picks up new types and columns, and `AUTO REFRESH ON` does so by itself. `DETACH` keeps the history.
- `TOKEN '…'` at the end of `ATTACH`, or `ALTER MCP SERVER x TOKEN '…'`, sets a bearer token.
  Nothing shows it again, but your transcript would: have a person run it.
- To change what it listens to, detach it and attach it again, in two calls.
- An event that can't be stored is skipped, and `system.error` has its `event_id` and `payload`.

## Subscribe

A subscription delivers matching events to a target, where a worker handles them. `PARTITION BY`
is the key: one key's events come one at a time and in order, and keys run in parallel.
`SHOW TARGETS` lists where you can deliver, and `SHOW TARGET TYPES` the options each kind takes.

```sql
CREATE TARGET TYPE IF NOT EXISTS langgraph VERSION 2
  TARGET OPTIONS (deployment_url TEXT NOT NULL, assistant TEXT NOT NULL)
  SUBSCRIPTION OPTIONS (input_map JSONB, context JSONB, thread_id TEXT);
CREATE TARGET triage TYPE langgraph
  OPTIONS (deployment_url = 'https://triage.example.com', assistant = 'triage');
```

```sql
CREATE SUBSCRIPTION long_runs AS
  SELECT * FROM agent.example.run_finished WHERE minutes > 30
  PARTITION BY branch
  COALESCE AFTER 5 SECONDS
  MAX ATTEMPTS 3
  DELIVER TO triage;

SELECT key, lag, status FROM system.keys WHERE subscription = 'long_runs';
```

- Only `DELIVER TO` is required. Without `PARTITION BY`, everything is one key, so serial.
- It starts from now. `FROM POSITION 0` starts from the beginning.
- `COALESCE AFTER` sends a burst as one delivery, once the key has been quiet that long.
- `WITH (…)` takes the options its target's type declares, each a constant or a column of the event
  (with `COALESCE AFTER`, a `PARTITION BY` column). For `langgraph`, `input_map` is the
  run's input as JSON, where `"$name"` is a column of the newest event and `"$*"` is all of
  them: `WITH (input_map = '{"messages": [{"role": "user", "content": "$branch"}]}')`. Without
  it the input is `{"events": [...]}`. `context` is the run's context in the same way, for what the
  graph's `context_schema` takes.
- `PARTITION BY` groups events for delivery, and `thread_id` says which agent thread they go to, as in
  `WITH (thread_id = thread)`. A UUID is the thread's id, and subscriptions with the same text share
  one. Without it each key has its own. A thread that's missing is created.
- `ALTER SUBSCRIPTION x AS SELECT …` repeats every clause you want to keep. The key can't change.
- `ALTER TARGET x OPTIONS (…)` changes only the options you name.
- An event the query itself fails on, such as `body::INT` on other text, is skipped. So is one with
  NULL in a column that a `NOT NULL` option without a default uses. The others still go out, and
  `system.error` has its `position`, `code` and `error`.
- A failed delivery is tried again after 1 second, then 2, 4 and so on, up to a minute. Change that
  with a clause such as `RETRY AFTER 10 SECONDS UP TO 5 MINUTES`; `RETRY AFTER 0 SECONDS` doesn't
  wait. `retry_at` in `system.keys` says when it's due.
- Each failed attempt is a `system.error` with its `positions`, `attempts` and `error`. After
  `MAX ATTEMPTS` the key parks: `SELECT name, key, error FROM system.error WHERE parked = TRUE`. Then
  `RESUME KEY x '<key>'` tries again, or `SKIP EVENT x '<key>' AT <_position>` moves past it.

To start an agent at set times, read a schedule instead of events:

```sql
CREATE SUBSCRIPTION morning_triage AS
  SELECT * FROM CRON('0 9 * * 1-5', 'America/Los_Angeles')
  DELIVER TO triage;
```

- `CRON` takes minute, hour, day of month, month and day of week, then an IANA time zone (`UTC` if
  left out). It's a subscription's only source, starts with the next time, and delivers a
  `system.cron.ticked` with `schedule`, `time_zone` and `scheduled_at`. To see past ones, read that.

## Keep state with a projection

A projection is a query whose result is kept up to date as events arrive. Read it like a table,
by a name with no dot in it:

```sql
CREATE PROJECTION branches AS
  SELECT branch, count(*) AS runs, latest_by_position(run) AS last_run
  FROM agent.example.run_finished
  GROUP BY branch;

CREATE PROJECTION long_branches AS
  SELECT b.branch, b.runs, r.minutes
  FROM branches b JOIN agent.example.run_finished r ON r.run = b.last_run
  WHERE r.minutes > 30;
```

```sql
SELECT * FROM branches WHERE runs > 1;
SELECT branch, _sources FROM branches AS OF POSITION 1;
```

- It covers the whole log, not only what comes after it.
- It can be a moment behind. To see an event you just inserted, wait for its `_position`:
  `SELECT … FROM branches WITH (MIN_POSITION = 1849302) WHERE …`. Do that in the next call: one
  that inserts reads projections as they were before it.
- After `CREATE` or `ALTER PROJECTION` it's `rebuilding`, and can't be read until it has gone through
  the log. `MIN_POSITION` waits for that too, for 30 seconds: give it that statement's
  `_position`, in the next call.
- `_sources` are the positions each row came from: `SELECT * FROM log WHERE _position IN (…)`.
- `WINDOW SESSION (30 MINUTES)` before `WHERE` splits each group where it went quiet that long,
  and `WINDOWSTART` is when each session began.
- `ON` takes only `a.x = b.x AND …`. Use `LEFT JOIN` to keep rows that match nothing.
- `GROUP BY` in a projection reads events, not another projection. `ORDER BY` and `LIMIT` go in
  the `SELECT` that reads it.
- `SHOW PROJECTIONS` says how far each one is. One that's `stopped` has the reason in `error`:
  fix the query with `ALTER PROJECTION x AS SELECT …`. If `error` says it reads another that
  stopped, fix that one. Only that one is in `system.error`.

For a fold the aggregates can't do, write the step from one state to the next. Call it with `(*)`:

```sql
CREATE AGGREGATE streak(e agent.example.run_finished) (
  STATE = INT,
  INIT = 0,
  STEP = $$ CASE WHEN e.minutes > 30 THEN 0 ELSE state + 1 END $$
);

SELECT branch, streak(*) AS quick_runs FROM agent.example.run_finished GROUP BY branch;
```

## Example

```sql
CREATE EVENT agent.example.note_taken VERSION 1 (
  topic TEXT NOT NULL,
  body TEXT
) DESCRIPTION 'An agent took a note.';

INSERT INTO agent.example.note_taken (topic, body)
VALUES ('standup', 'The drift ratchet is in.');

SELECT _position, topic, body
FROM agent.example.note_taken
ORDER BY _position;
```

## Read more

If you have the `swb` command, `swb docs read guide/events` prints a page, and
`swb docs search <words>` finds a section. `reference/spec` is the whole language. In a checkout of
Switchboard, the pages are in docs/.

- `guide/`: getting-started, why-switchboard, events, mcp-servers, subscriptions, agent-runs, projections, shared-definitions, review-pull-requests, daily-report, live-agent-cards, board, worker-agent, running-the-server
- `workers/`: overview, codex, claude, pi, langgraph, custom, typescript-sdk, python-sdk
- `reference/`: run-statement, mcp-events, sql/overview, sql/events, sql/insert, sql/select, sql/mcp-servers, sql/subscriptions, sql/targets, sql/projections, system-objects, worker-protocol, spec
- `cli/`: overview, docs
