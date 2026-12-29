---
name: switchboard
description: "How to write Switchboard's SQL dialect: events, inserts, selects, MCP servers, subscriptions, targets, projections."
---

# Writing Switchboard SQL

One log, written with `INSERT` and read with `SELECT`. It looks like Postgres but it's a small
language of its own: if it isn't here, it probably isn't supported, and the error says what
to use instead. Projections and `DELIVER TO CURRENT`
don't run yet.

## Write this / Not

| Write this | Not | Why |
| --- | --- | --- |
| `PARTITION BY call_id` | `KEY BY call_id` | `PARTITION BY` is the subscription's key |
| `COALESCE AFTER 5 SECONDS` as a clause | `COALESCE AFTER` inside `WITH (…)` | `WITH (…)` holds only the target type's `SUBSCRIPTION OPTIONS` |
| `DELIVER TO CURRENT` inside a leased run | a hard-coded thread or session id | the layer resolves the run's lease token to its own target and key |
| `INSERT INTO agent.<id>.<thing> …` for a result | waiting on a `delivery.completed` event | there's no result event. The agent writes what matters as its own events |
| `CREATE EVENT` before inserting | inserting into an undefined event | nothing is inferred from a first insert |
| `UNIQUE (…)` on the event definition | read, then insert if missing | when two writers race, the second insert fails and names the existing event |
| `RESUME KEY` / `SKIP EVENT` | `UPDATE system.keys …` | the log is append-only, and `system.keys` is a read-only view |
| `FROM x@1` to pin a version | assuming `FROM x` returns events as written | `FROM x` reads the latest version and upcasts older events |

| `'5 minutes'` compared with a column | `INTERVAL '5 minutes'` | a string takes the type of what it's compared with |
| `FROM a.x, a.y` for both types' events | `UNION`, or expecting a join | commas are a union with the columns both share |
| `ALTER MCP SERVER x REFRESH` | `ALTER EVENT x.…` | an attached server defines its own events |
| `WHERE _position > 1849302` for the next page | `OFFSET` | results stop at 1000 rows and say `truncated` |
| `x = 'a' OR x = 'b'`, `x IN ('a', 'b')` | `LIKE`, `BETWEEN`, `now()` | `coalesce` is the only function |
| `count` the rows you get back | `count(*)`, `GROUP BY` | there are no aggregates yet |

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

## Insert

- List the columns. Values are literals: strings, numbers, `TRUE`, `FALSE`, `NULL`, `ARRAY['a']`.
  Timestamps are strings like `'2026-01-31T09:30:00Z'`, and JSON is a string like `'{"a": 1}'`.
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

```sql
SELECT _position, _event, coalesce(data ->> 'run', 'none') AS run
FROM log
WHERE _appended_by <> 'ci' AND (data ->> 'minutes')::DOUBLE PRECISION > 1
ORDER BY _position DESC
LIMIT 20;
```

`FROM system.event.created` lists the event types, each with the statement that made it in
`definition`.

## Attach an MCP server

One statement turns the event types an MCP Events server offers into events named
`<server>.<event>`, and appends each one as it happens, from now on:

```sql
ATTACH MCP SERVER pagerduty URL 'https://mcp.pagerduty.com'
  LISTEN incident.triggered (priority = 'P1'), incident.resolved;

SELECT event, status, error FROM system.mcp_servers WHERE server = 'pagerduty';
SELECT * FROM pagerduty.incident.triggered;

ALTER MCP SERVER pagerduty REFRESH;
DETACH MCP SERVER pagerduty;
```

- Without `LISTEN` it takes every type. The arguments are the server's own filters.
- Quote names that aren't lower case or have a hyphen: `LISTEN "clock-tick" ("everyNth" = 5)`.
- `REFRESH` picks up new types and columns. `DETACH` keeps the history.
- To change what it listens to, detach it and attach it again.

## Subscribe

A subscription delivers matching events to a target, where a worker handles them. `PARTITION BY`
is the key: one key's events come one at a time and in order, and keys run in parallel.
`SHOW TARGETS` lists where you can deliver, and `SHOW TARGET TYPES` the options each kind takes.

```sql
CREATE TARGET TYPE IF NOT EXISTS langgraph VERSION 1
  TARGET OPTIONS (deployment_url TEXT NOT NULL, assistant TEXT NOT NULL)
  SUBSCRIPTION OPTIONS (input_map JSONB);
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
- `WITH (…)` takes the options its target's type declares. For `langgraph`, `input_map` is the
  run's input as JSON, where `"$name"` is a column of the newest event and `"$*"` is all of
  them: `WITH (input_map = '{"messages": [{"role": "user", "content": "$branch"}]}')`. Without
  it the input is `{"events": [...]}`.
- `ALTER SUBSCRIPTION x AS SELECT …` repeats every clause you want to keep. The key can't change.
- `ALTER TARGET x OPTIONS (…)` changes only the options you name.
- After `MAX ATTEMPTS` failures the key parks and `system.key.parked` says why. Then
  `RESUME KEY x '<key>'` tries again, or `SKIP EVENT x '<key>' AT <_position>` moves past it.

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

The full language is in docs/spec.md.
