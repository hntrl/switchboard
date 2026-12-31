# Switchboard spec

Status: normative

Switchboard (the event layer) is a durable, append-only log of everything that happens in an agent's world. It sits outside any harness. Agents and people use it through one SQL interface, and everything in it is a named resource created with DDL.

- **EVENT:** A named, versioned event type with a schema. Publishing is `INSERT`.
- **MCP SERVER:** An attached MCP Events producer. Attaching it creates its events and listens to them.
- **SUBSCRIPTION:** A durable, keyed queue over the log, delivered to a target.
- **TARGET TYPE / TARGET:** A typed, stable delivery identity, such as a Codex setup for one repo or a LangGraph assistant.
- **PROJECTION:** State that a projector folds from the log in order. You query it like a table, now or as of any earlier position.
- **AGGREGATE:** A pure fold function, for projections the built-in aggregates can't express.

> **Scope.** One instance holds one log, with no tenancy and no access control. Deletion and retention are out of scope. Agents create subscriptions and projections at runtime, and these are durable resources; they don't replace harness checkpoints. Recording the agent's own trace is optional. The SQL borrows from ksqlDB and Postgres but is implemented here.

## Interfaces

There are four, and each has one job.

| interface | who uses it | what it does |
| --- | --- | --- |
| **`run_statement` tool** (MCP) | agents, people, workers' control loops | every statement below |
| **Worker protocol** | worker processes, through the worker SDK | consume subscriptions by lease: take, ack, extend, release |
| **MCP Events surface** | any MCP client | read-only: `events/list`, `events/poll`, `events/stream` over the log |
| **Live reads** | web pages and other UIs | read-only: one `SELECT`, answered again each time its rows change |

| statement | does |
| --- | --- |
| `CREATE / ALTER / DROP EVENT` | define and version event types |
| `INSERT INTO <event> [IN RESPONSE TO (ids)]` | publish |
| `SELECT … [AS OF POSITION n] [WITH (MIN_POSITION = n)]` | read events, `log`, and projections |
| `ATTACH / ALTER / DETACH MCP SERVER` | attach an MCP Events producer |
| `CREATE / ALTER / DROP SUBSCRIPTION` | a keyed queue delivered to a target |
| `RESUME KEY`, `SKIP EVENT` | recover a parked subscription key |
| `CREATE TARGET TYPE`, `CREATE / ALTER / DROP TARGET` | typed delivery identities |
| `CREATE / ALTER / DROP PROJECTION`, `CREATE AGGREGATE` | durable folded state |
| `SHOW …`, `system.*` views | introspection |

## The log and events

### One log, ordered by position

Every event gets a `_position`, one total order across the whole log. There are no streams. Anything a stream would give comes from elsewhere:

| a stream usually gives | here it comes from |
| --- | --- |
| per-subject ordering | `_position`, so every filter returns events in order |
| a routing key | `PARTITION BY` on a subscription, chosen when you read |
| optimistic concurrency | `UNIQUE` on an event definition |

### Events

An event type exists only once it's created, either explicitly or by `ATTACH MCP SERVER`. Nothing is inferred from a first insert.

```sql
CREATE EVENT agent.triage.pr_triaged VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL,
  severity TEXT CHECK (severity IN ('low', 'high')),
  reason TEXT,
  UNIQUE (repo, number)            -- one verdict per PR; a second insert is rejected
) DESCRIPTION 'An agent triaged a pull request.';

INSERT INTO agent.triage.pr_triaged (repo, number, severity, reason)
VALUES ('langchain-ai/langgraph', 9945, 'high', 'touches checkpoint serialization');
```

- **Versions use upcasters.** `ALTER EVENT … ADD VERSION 2 (…) UPCAST FROM 1 AS SELECT *, false AS draft`. Stored events keep the version they were written with. `FROM x` reads at the latest version and upcasts older events as they're read; `FROM x@1` returns only events written at version 1 or earlier, as version 1. Versions are consecutive, and an `UPCAST` reads the version just before its own. New nullable columns don't need an `UPCAST`; any other change is refused without one.
- **Upcasts are checked on read.** `ALTER EVENT` doesn't run the `UPCAST` on stored events. It's still refused for what the statement itself shows, such as a wrong type. A read fails when it gets to an event whose `UPCAST` fails, or leaves a `NOT NULL` column NULL, and the error has the event's type, version and `_position`. Only the columns a query uses are worked out, so a read that doesn't use that column still works, and so does `FROM x@1`. In an `UPCAST`, a named item wins over `*`, and columns it leaves out are NULL.
- **`DROP EVENT` keeps history.** The type's events stay in `log`. Creating the name again starts at a higher version, and the new type doesn't read the old one's events.
- **`UNIQUE` is the concurrency tool.** When two writers race on the same decision, such as two threads both claiming a Slack message, the second insert fails and the error names the existing event's `_id` and `_position`. It covers every version of the type, so it can't use a column an `UPCAST` computes. It can't use `JSONB` or array columns, and a key with a NULL in it never collides. The general form, Dynamic Consistency Boundaries (fail if anything matching a query arrived after the position I read), is deferred until something needs it.
- **Naming.** An event name has a namespace: at least two segments, joined by dots. Unquoted names fold to lower case. `system.*` is reserved for the layer, and declared columns can't start with `_`. Attached servers' events are `<server>.<event>`. Agents' own types go under `agent.<id>.*` by convention.
- **Unions.** `log` is every event, with system columns plus a `data` JSON column. A prefix such as `github.*` is the union of the types under it, at any depth, with their shared columns plus `data`. `FROM x, y` is the union of those two, not a join. Giving each its own alias, or writing a column as one of theirs, is an error that shows the query with `JOIN … ON`. A column is shared when every type has it with the same type. `data` is the payload as it was written, before any `UPCAST`.

### System columns

Set by the layer on every event:

| column | meaning |
| --- | --- |
| `_event`, `_version` | type name, and the version it was written with |
| `_id` | event id, supplied by the writer or generated. Inserts are idempotent on `(_appended_by, _id)` |
| `_position` | total order over the log |
| `_occurred_at`, `_recorded_at` | when it happened, if the writer says, and when it was appended |
| `_appended_by` | the caller identity on the inserting connection |
| `_in_response_to` | ids from `INSERT … IN RESPONSE TO (ids)` |

The `run_statement` tool takes the caller identity from the `Switchboard-Caller` header, and records `anonymous` without one. It's a name, not a credential.

A repeated `(_appended_by, _id)` returns the existing event, marked `duplicate`, and adds nothing, whatever the rest of the row says. A writer sets `_id` and `_occurred_at` as columns, and `_in_response_to` only with `IN RESPONSE TO`. Everything else is the layer's.

Provenance is the last two columns, and both are plain insert-time facts. Following `_in_response_to` back is a recursive query. Reads can replay from any position, including `0`, and retention is unbounded. That's what makes perfect memory possible.

### Writing and reading

- **An `INSERT` is all or nothing.** It holds literals, never expressions. `NULL` and a column left out are the same thing.
- **Results are always in a total order.** `_position` breaks every tie, and is the whole order without an `ORDER BY`. Text sorts and compares by its bytes. NULLs sort last, or first with `DESC`.
- **A `SELECT` returns at most 1000 rows**, and says `truncated` when there were more. Page with `WHERE _position > <last>`. `OFFSET` works too, but it reads all it skips.
- **`DISTINCT` keeps each row once,** where the first of them came. `ORDER BY` then takes only what's selected, and `JSONB` and arrays can't be selected.
- **An expression in a `SELECT` needs a name** (`AS`), and no two outputs share one.
- **Types.** `TEXT`, `INT`, `BIGINT`, `DOUBLE PRECISION`, `BOOLEAN`, `TIMESTAMPTZ`, `INTERVAL`, `JSONB`, and arrays of the first five. A string literal takes the type of what it's compared with. Numbers widen; anything else needs a cast. Timestamps are kept to the microsecond and intervals in whole seconds. Both are shown and cast to text as Postgres prints them, in UTC and with 24 hours always a day: `2026-01-31 09:30:00+00`, `1 day 02:00:00`. Numbers inside `JSONB` are 64-bit integers or doubles.
- **Text functions count characters and compare bytes.** `LIKE` matches the whole text: `%` is anything, `_` is one character, and a backslash makes the next one plain. A pattern that ends with a backslash is an error. `ILIKE`, `lower` and `upper` use Unicode's case, one character for one, whatever collation the database has.
- **NULL in, NULL out,** for every operator and function but `coalesce`, `greatest` and `least`, which skip it, and `nullif(a, b)`, which is `a` unless the two are equal. `||` takes text on at least one side, and writes out a number that isn't a double, or a boolean, on the other.
- **`round(x)` gives a double,** and takes a half to the even side.
- **Every function is pure.** There's no clock and no randomness, because a query has to give the same result when it's read again.
- **A call takes effect as a whole, or not at all.** Nothing runs unless all of the text parses. Then its statements run in order, in one transaction, and each sees what the ones before it did. If one fails, none of them happened, and the error says which one it was. Nobody else sees any of it before the call ends.
- **A call that only reads has one snapshot.** All its `SELECT`s see the log at the same position, and it never waits for a writer.

### Grammar

Keywords are case-insensitive. `expr` is as in Postgres, limited to what's listed.

```ebnf
statement    = create_event | alter_event | drop_event | insert | select
             | attach | alter_mcp | detach
             | create_type | drop_type | create_target | alter_target | drop_target
             | create_sub | alter_sub | drop_sub | resume | skip | show
             | create_proj | alter_proj | drop_proj | create_agg ;
create_event = "CREATE" "EVENT" event schema ;
alter_event  = "ALTER" "EVENT" event "ADD" schema
               [ "UPCAST" "FROM" version "AS" "SELECT" items ] ;
drop_event   = "DROP" "EVENT" event ;
schema       = "VERSION" version "(" [ element { "," element } ] ")" [ "DESCRIPTION" string ] ;
element      = column type { "NOT" "NULL" | "CHECK" "(" expr ")" }
             | "UNIQUE" "(" column { "," column } ")" ;

attach       = "ATTACH" "MCP" "SERVER" name "URL" string [ "LISTEN" listen { "," listen } ]
               [ "TOKEN" string ] [ auto_refresh ] ;
listen       = event [ "(" name "=" value { "," name "=" value } ")" ] ;
alter_mcp    = "ALTER" "MCP" "SERVER" name ( "REFRESH" | auto_refresh | "TOKEN" string ) ;
auto_refresh = "AUTO" "REFRESH" ( "ON" | "OFF" ) ;
detach       = "DETACH" "MCP" "SERVER" name ;

create_type  = "CREATE" "TARGET" "TYPE" [ "IF" "NOT" "EXISTS" ] name "VERSION" version
               [ "TARGET" "OPTIONS" options ] [ "SUBSCRIPTION" "OPTIONS" options ] ;
options      = "(" option { "," option } ")" ;
option       = name type [ "NOT" "NULL" ] [ "DEFAULT" value ] ;
drop_type    = "DROP" "TARGET" "TYPE" name ;
create_target = "CREATE" "TARGET" name "TYPE" name [ "OPTIONS" settings ] ;
alter_target = "ALTER" "TARGET" name "OPTIONS" settings ;
drop_target  = "DROP" "TARGET" name ;
settings     = "(" name "=" value { "," name "=" value } ")" ;

create_sub   = "CREATE" "SUBSCRIPTION" name "AS" events { clause | "FROM" "POSITION" integer } ;
alter_sub    = "ALTER" "SUBSCRIPTION" name "AS" events { clause } ;
drop_sub     = "DROP" "SUBSCRIPTION" name ;
clause       = "PARTITION" "BY" column { "," column }
             | "COALESCE" "AFTER" duration
             | "MAX" "ATTEMPTS" integer
             | "RETRY" "AFTER" duration [ "UP" "TO" duration ]
             | "DELIVER" "TO" ( name | "CURRENT" )
             | "WITH" "(" name "=" ( value | column ) { "," name "=" ( value | column ) } ")" ;
resume       = "RESUME" "KEY" name string ;
skip         = "SKIP" "EVENT" name string "AT" integer ;
duration     = integer ( "SECOND" | "MINUTE" | "HOUR" | "DAY" | "SECONDS" | "MINUTES" | "HOURS" | "DAYS" ) ;

create_proj  = "CREATE" "PROJECTION" name "AS" "SELECT" items from [ join ] rows ;
alter_proj   = "ALTER" "PROJECTION" name "AS" "SELECT" items from [ join ] rows ;
drop_proj    = "DROP" "PROJECTION" name ;
create_agg   = "CREATE" "AGGREGATE" name "(" name source { "," source } ")"
               "(" "STATE" "=" type "," "INIT" "=" value "," "STEP" "=" string ")" ;

show         = "SHOW" ( "EVENTS" | "TARGETS" | "TARGET" "TYPES" | "SUBSCRIPTIONS" | "KEYS"
                      | "PROJECTIONS" | "MCP" "SERVERS" ) ;

insert       = "INSERT" "INTO" event [ "IN" "RESPONSE" "TO" "(" string { "," string } ")" ]
               "(" column { "," column } ")" "VALUES" row { "," row } ;
row          = "(" value { "," value } ")" ;
value        = literal | "ARRAY" "[" [ literal { "," literal } ] "]" ;

select       = "SELECT" [ "DISTINCT" ] items from [ join ] [ "AS" "OF" "POSITION" integer ]
               [ "WITH" "(" "MIN_POSITION" "=" integer ")" ] rows [ "HAVING" expr ]
               [ "ORDER" "BY" order { "," order } ] [ "LIMIT" integer ] [ "OFFSET" integer ] ;
events       = "SELECT" items ( from | "FROM" cron [ [ "AS" ] alias ] ) [ "WHERE" expr ] ;
cron         = "CRON" "(" string [ "," string ] ")" ;
from         = "FROM" source { "," source } [ [ "AS" ] alias ] ;
join         = [ "INNER" | "LEFT" [ "OUTER" ] ] "JOIN" source [ [ "AS" ] alias ] "ON" expr ;
rows         = [ "WINDOW" "SESSION" "(" duration ")" ] [ "WHERE" expr ]
               [ "GROUP" "BY" expr { "," expr } ] ;
items        = item { "," item } ;
item         = "*" | expr [ "AS" name ] ;
source       = "log" | event [ "@" version ] | event "." "*" | projection | "system" "." view ;
view         = "events" | "mcp_servers" | "target_types" | "targets" | "subscriptions" | "keys"
             | "projections" ;
order        = expr [ "ASC" | "DESC" ] [ "NULLS" ( "FIRST" | "LAST" ) ] ;

expr         = literal | [ alias "." ] column | "(" expr ")" | "-" expr | "NOT" expr
             | expr ( "+" | "-" | "*" | "/" | "%" ) expr
             | expr ( "=" | "<>" | "<" | "<=" | ">" | ">=" ) expr
             | expr ( "AND" | "OR" ) expr
             | expr ( "->" | "->>" ) ( string | integer )
             | expr "IS" [ "NOT" ] "NULL"
             | expr [ "NOT" ] "IN" "(" expr { "," expr } ")"
             | expr "=" "ANY" "(" expr ")"
             | expr [ "NOT" ] "BETWEEN" expr "AND" expr
             | expr [ "NOT" ] ( "LIKE" | "ILIKE" ) expr | expr "||" expr
             | "CASE" [ expr ] { "WHEN" expr "THEN" expr } [ "ELSE" expr ] "END"
             | "CAST" "(" expr "AS" type ")" | expr "::" type
             | ( "coalesce" | "greatest" | "least" ) "(" expr { "," expr } ")"
             | "nullif" "(" expr "," expr ")"
             | ( "lower" | "upper" | "length" | "trim" | "round" ) "(" expr ")"
             | "substring" "(" expr ( "," | "FROM" ) expr [ ( "," | "FOR" ) expr ] ")"
             | "jsonb_set" "(" expr "," string "," expr ")" | "to_jsonb" "(" expr ")"
             | "count" "(" ( "*" | expr ) ")" | fold "(" expr ")" | aggregate "(" "*" ")" ;
fold         = "sum" | "min" | "max" | "latest_by_position" | "collect_list" | "collect_set" ;
```

`aggregate` is the name of a `CREATE AGGREGATE`. An event's name has a dot in it, and a projection's doesn't.

## Attaching MCP Events servers

An MCP Events server is a producer. Attaching one is a single statement:

```sql
ATTACH MCP SERVER github URL 'https://mcp.github.com';          -- every event type it offers

ATTACH MCP SERVER pagerduty URL 'https://mcp.pagerduty.com'
  LISTEN incident.triggered (priority = 'P1'),                  -- SEP-3415 subscription arguments
         incident.resolved
  TOKEN 'a-bearer-token';
```

```sql
ALTER MCP SERVER pagerduty REFRESH;             -- re-read events/list: new types, new versions
```

```sql
ALTER MCP SERVER pagerduty AUTO REFRESH ON;     -- do that whenever they change
ALTER MCP SERVER pagerduty TOKEN 'another';     -- reconnect with another token
DETACH MCP SERVER pagerduty;                    -- stop listening; history stays
```

- **It creates events.** There's one `EVENT` per listened type, `<server>.<event>`, with columns from that type's `payloadSchema`. Strings, integers, numbers, booleans and arrays of them get their own types, and anything else is `JSONB`. Every column is nullable. A field with no column is still in the stored payload, so `log` shows it in `data`.
- **The server is asked before the call starts.** `ATTACH` and `REFRESH` read its list of event types while nothing is locked. So neither can follow another statement about the same server in one call: it's refused, and has to be sent by itself.
- **The server owns their definitions.** Only a refresh changes them. It adds a version where the `payloadSchema` changed and keeps each listener's cursor. To listen to something else, `DETACH` and attach again.
- **`AUTO REFRESH ON` refreshes by itself.** It's off by default. The layer opens a `subscriptions/listen` stream and refreshes on `notifications/events/list_changed`, and it also reads `events/list` every 10 minutes, for servers that don't send it. A refresh that changes something is recorded with `mcp:<server>` as its caller, and one that doesn't isn't recorded. One that can't be made changes nothing, and `refresh_error` in `system.mcp_servers` says why until one succeeds. The first of a run of failures is also a `system.error`.
- **The layer runs the listeners.** Each listener uses whatever delivery mode the server offers (push, poll, or webhook to an endpoint the layer exposes) and appends what arrives. The upstream `eventId` becomes `_id` and the upstream timestamp becomes `_occurred_at`, so replays dedupe. `_appended_by` names the subscription, because an `eventId` is unique only within one.
- **The layer owns the cursors.** Each listener's upstream cursor is stored in the same transaction as the batch it appended, so a restart resumes exactly where it stopped. A new listener starts from now. If the server says it skipped events, that's a `system.error`, and `last_gap` in `system.mcp_servers` says when.
- **Failures don't lose events.** A listener that can't reach its server is `retrying`. One the server refuses for good is `stopped`, with the reason in `error` and its cursor where it was. A `REFRESH` or a restart tries again. Both are a `system.error`: once when a server starts to fail, not for each retry or listener.
- **An event that can't be stored is skipped.** One that doesn't fit its columns, for example, doesn't hold up the ones after it: the rest of its batch is stored, and the cursor moves past it in the same transaction. That transaction also inserts a `system.error` with the outcome `event_skipped` and the whole message as `payload`. One that the server sends again is there once. The server's token is replaced by `<hidden>`, in case the message quotes it. In `system.mcp_servers`, `last_skip`, `skipped_id` and `skip_reason` have the last one.
- **Tokens stay out of the log.** A token is stored in a table of its own, by server and URL. No `system.*` event or view, printed statement, error or log line shows it, and `has_token` in `system.mcp_server.attached` and `altered` only says that there is one. `ALTER … TOKEN` replaces it and reconnects the server's listeners from their cursors, and `DETACH` deletes it.

These listeners are the only outbound connections the layer makes. Producers that aren't MCP servers just `INSERT`.

**The read-only MCP Events surface.** The layer is also an MCP Events server for clients that only want to watch. `events/list` lists every `EVENT`, with its columns as `payloadSchema`. `events/poll` is `SELECT … WHERE _position > cursor`, with the arguments as the filter: each names a column and the value it has to equal, and `_where` is a condition in the dialect (`{"_where": "n > 1 AND tag LIKE 'a%'"}`), parsed and bound like any other. A bad one is an invalid-params error with the usual message. The `eventId` is the position, because `_id` is unique only within a writer. `events/stream` is the same query as a live tail, and ends if the event type is dropped or loses a column. Webhook delivery isn't offered, and SEP-3415 makes every mode optional. A client that needs keys, leases or retries should use a subscription.

## Subscriptions

A subscription is a durable, keyed queue over the log. It says *what* to consume (a query), *how it's keyed* (`PARTITION BY`), *where it goes* (`DELIVER TO` a target), and the delivery policy. It doesn't say how delivery happens. That's worker code.

```sql
-- one LangGraph thread per call
CREATE SUBSCRIPTION call_notes AS
  SELECT * FROM gong.transcript.created, gong.transcript.updated
  PARTITION BY call_id
  DELIVER TO call_notes_agent;

-- CI fails on a PR: Codex fixes it, one Codex session per PR
CREATE SUBSCRIPTION fix_ci AS
  SELECT * FROM github.check.failed WHERE repo = 'langchain-ai/langgraph'
  PARTITION BY repo, number
  MAX ATTEMPTS 3
  RETRY AFTER 10 SECONDS UP TO 5 MINUTES
  DELIVER TO langgraph_codex
  WITH (prompt = 'Fix the failing check and push to the PR branch.');

-- a busy Slack thread: one run per burst, not per message
CREATE SUBSCRIPTION support_threads AS
  SELECT * FROM slack.message.posted WHERE channel = 'C0SUPPORT'
  PARTITION BY channel, thread_ts
  COALESCE AFTER 5 SECONDS
  DELIVER TO support_agent
  WITH (prompt = 'Answer the thread, or say who should.');
```

| clause | meaning |
| --- | --- |
| `PARTITION BY` | the key. Each key is its own lane: events in `_position` order, one delivery at a time, lanes running in parallel. Leaving it out means a single key, so fully serial delivery |
| `COALESCE AFTER d` | deliver everything pending for a key as one batch, once the key has been quiet for `d`. A batch holds at most 1000 events, and the rest are the next one |
| `MAX ATTEMPTS n` | failed deliveries before the key parks (default 5) |
| `RETRY AFTER d UP TO e` | how long the key waits after a failed delivery: `d` after the first, then twice as long each time, up to `e` (default `RETRY AFTER 1 SECOND UP TO 1 MINUTE`). Without `UP TO` it's up to a minute, or `d` if that's longer. `RETRY AFTER 0 SECONDS` doesn't wait |
| `DELIVER TO t` / `DELIVER TO CURRENT` | a target, or the target and key of the run issuing the statement (see Lease tokens) |
| `WITH (…)` | only the options the target type declares as `SUBSCRIPTION OPTIONS`, each a constant or a column of the event, checked on create (see Options) |
| `FROM POSITION n` | the first position a new subscription reads. It defaults to now, and `0` is the whole log. `ALTER SUBSCRIPTION` keeps each key's position, and a changed `WHERE` applies from there on |

`ALTER SUBSCRIPTION` states the whole definition again, and a clause left out goes back to its default. It can't change `PARTITION BY`, because the keys would be different ones. A statement that would leave a subscription's query without a column it uses is refused.

### Schedules

A subscription can read a schedule instead of events. Each time it comes up, the layer appends a **tick**, and the subscription delivers that like any other event:

```sql
-- 9:00 from Monday to Friday, in Los Angeles
CREATE SUBSCRIPTION morning_report AS
  SELECT * FROM CRON('0 9 * * 1-5', 'America/Los_Angeles')
  DELIVER TO support_agent
  WITH (prompt = 'Write up what came in since the last report.');
```

- **The schedule** has the five fields of cron: minute, hour, day of month, month and day of week. A field is `*`, a number, a range such as `1-5`, a step such as `*/15` or `8-18/2`, or a list of those. Months and days of the week can be names, such as `JAN` and `MON`, and Sunday is `0` or `7`. When both the day of month and the day of week are set, a day that matches either one counts.
- **The time zone** is an IANA name, and `UTC` if it's left out. The zones are the ones built into the layer, so every server on a log has the same.
- **A tick** is a `system.cron.ticked` event with `schedule`, `time_zone` and `scheduled_at`. Its `_occurred_at` is the scheduled time too, however late it was appended. `CRON(…)` reads only the ticks of its own schedule and zone.
- **There's one tick for each schedule and time.** Restarts and several servers don't add more, and subscriptions with the same schedule and zone read the same one. A schedule is the same if it's written the same, whatever the spaces.
- **A schedule ticks only while a subscription reads it.** A new subscription, or one altered to another schedule, starts with the next time.
- **Times that were missed** while no server was running get one tick, for the last of them.
- **When clocks change,** a schedule with only numbers, ranges and lists for its minute and hour comes up once for each time it names. If the clocks skip that time, it comes up when they jump, and if they repeat it, only the first time. One with a `*` or a step follows the clock: what's skipped doesn't come up, and what's repeated comes up twice.

`CRON(…)` is a subscription's only source. Nothing else reads it: `SELECT * FROM system.cron.ticked` has the ticks so far.

### What a key does

A key is the `PARTITION BY` value, such as call 42. It's the unit of:

- **Order:** a key's events are delivered one at a time, in log order.
- **Exclusivity:** a key's lease goes to one worker at a time, so two workers can't both start a run for the same event.
- **Identity:** a worker gives each key a harness session of its own, unless an option says which to use (see Threads).
- **Failure:** an event that can't be delivered parks only its key, and the other keys keep flowing.

As text, a key is the column's value, or a JSON array when there are several columns. NULL is the empty string, and so is the key of a subscription without `PARTITION BY`. A key over 512 bytes is cut to its first 100 characters and a hash.

Keys belong only to subscriptions. Events don't have them, and projections don't use them.

### Options

An option in `WITH` is a constant, or a column that the layer reads from the event for each delivery:

```sql
-- comments go to the thread that the app opened for the ticket
CREATE EVENT support.comment.posted VERSION 1 (ticket TEXT NOT NULL, thread TEXT, body TEXT);

CREATE SUBSCRIPTION ticket_comments AS
  SELECT * FROM support.comment.posted
  PARTITION BY ticket
  DELIVER TO call_notes_agent
  WITH (thread_id = thread);
```

- **A column** is found as in `PARTITION BY`: an output of the query first, then a column of the event. It has to have the option's type, which is checked on create.
- **NULL** in the column is as if the option weren't set, so its default applies. If it's `NOT NULL` without one, the event is skipped, as when the query fails on it (see Failure).
- **With `COALESCE AFTER`** a delivery can hold several events, so an option can only use a `PARTITION BY` column, which has the same value in all of them.
- **The layer gives an option no meaning.** The lease carries the values, and what they do is up to the worker.

### The worker protocol

Workers consume through a small non-SQL protocol, wrapped by the worker SDK. The lease semantics live in the layer, because several workers share a subscription and only the store can hand out keys atomically.

| call | effect |
| --- | --- |
| `subscriptions/take (subscription, limit, lease, wait)` | returns the head event (or coalesced batch) of up to `limit` unleased keys, and locks those keys. Blocks up to `wait` |
| `subscriptions/ack (lease)` | advances the key past the delivered events and unlocks it. The run's token goes on. Inserts no event |
| `subscriptions/extend (lease, duration)` | pushes the deadline out: the lease's before the ack, and the token's after it |
| `subscriptions/release (lease, error)` | before the ack, unlocks without advancing. With an `error`, it counts as a failed attempt. After the ack, ends the token |
| expiry | before the ack, unlocks without advancing, and counts as a failed attempt. After it, ends the token |

Each call is one JSON-RPC request, POSTed to `/worker`. The `Switchboard-Caller` header names the worker, and `leased_by` shows it, so each process needs its own. Times are in seconds: `lease` and `duration` up to a day, and `wait` up to 30. `limit` goes up to 100.

`take` returns `{"leases": [{lease, token, key, origin, options, attempt, leased_until, positions, events}]}`, where `origin` is the subscription the key belongs to, `options` has a value for every option the target type declares, `events` holds what the subscription's query selects, and `positions` where each one is in the log. `ack`, `extend` and `release` fail with code `-32001` once the lease has ended, or its token after an ack. An `ack` that arrives late still counts, unless the key has been freed already, and a repeated one changes nothing.

**An ack means the harness has the events**, not that its run is over. Once a harness has accepted a run, recovering it is the harness's business: the layer doesn't watch the run, and a run that fails afterwards isn't delivered again. The key's next events can go out while it's still going.

Delivery is at-least-once: ack after the harness accepts, never before. A worker that dies in between leaves events that are delivered again, though a run has started on them. To make a side effect happen at most once, the agent records its intent as an event with a `UNIQUE` constraint, for example `agent.<id>.slack_post.requested` with `UNIQUE (in_reply_to)`. Whatever performs the post subscribes to that request. A redelivered run's second insert is rejected.

### Lease tokens and `DELIVER TO CURRENT`

Every lease carries a **token**, which belongs to the run it starts and lasts until that run ends. The worker passes it into the harness run by mounting the layer's `run_statement` tool for that run with the token attached. A LangGraph run gets the token in its context instead, for the graph's own MCP client to send. The agent then talks to the layer on its own connection, and that gives two things:

- **Provenance.** The mounted tool adds `IN RESPONSE TO (leased event ids)` to the agent's inserts, after any ids the agent names itself, and `_appended_by` is the run's target. Every delivery of a key has the same name, so an `_id` the agent repeats on a redelivery is a duplicate. The layer's insert path never looks at leases.
- **`DELIVER TO CURRENT`.** This resolves the token to the run's own target, key and options, so later events come back to the same session:

```sql
-- inside a Codex run fixing PR 9945
CREATE SUBSCRIPTION watch_9945 AS
  SELECT * FROM github.check.*
  WHERE repo = 'langchain-ai/langgraph' AND number = 9945
  DELIVER TO CURRENT;
```

Such a subscription has one key, the run's own, so it takes no `PARTITION BY`. It starts with the options the run was delivered with, and its own `WITH` replaces the ones it names. Each has its own lease, so the thread takes their deliveries in turn, as with any two subscriptions that share one. `origin` and `origin_key` in `system.subscriptions` say whose key it is, and stay the same when a run it starts creates another one. It goes on until someone drops it.

A token is the `Switchboard-Token` header of a request to `/mcp`. It outlives the ack, for as long as the worker extends it, and it can't ack, extend or release anything itself. It's checked at the start of each call. A call is refused once the run has ended, or once the lease has ended without an ack, so a run that lost its key can't go on writing as if it still had it. If the worker dies, the token runs out.

### Failure

After a failed attempt, the key waits before its events are delivered again, for as long as the subscription's `RETRY AFTER` says. The layer keeps the time, so every worker holds to it, and `retry_at` in `system.keys` shows it. Other keys don't wait. A `release` without an `error` isn't a failed attempt, so the key is free at once. `SKIP EVENT` ends the wait, and a parked key that's resumed starts over without one.

Each failed attempt inserts a `system.error` with the outcome `delivery_failed`, the worker's error and the events' `positions`. A key that uses up `MAX ATTEMPTS` **parks**, and the last of them has `parked` set to TRUE. A supervisor is just a subscription on those. Recovery:

```sql
RESUME KEY call_notes '42';               -- retry from where it stopped
SKIP EVENT call_notes '42' AT 1849302;    -- move past the poison event, then resume
```

A key keeps queueing events while it's parked. `SKIP EVENT` takes any event that's waiting out of the queue, unless the key is leased, and `RESUME KEY` needs a key that's parked.

**A query that fails on an event skips it.** The `WHERE`, `PARTITION BY` or `SELECT` can fail on a value, such as a cast of text that isn't a number, and so can an `UPCAST` they need. Trying again wouldn't help, so `RETRY AFTER` and `MAX ATTEMPTS` don't apply: the layer inserts a `system.error` with the outcome `event_skipped` and moves past that event, in one transaction. Everything else still goes out, including the rest of a coalesced batch, and it isn't a failed attempt.

- **A NULL that an option can't take** is treated the same way: when a `NOT NULL` option without a default gets its value from a column, and that's NULL in the event.
- **It's recorded once** for each subscription and event. `key` is NULL if the `WHERE` or `PARTITION BY` failed, because the event has no key yet.
- **A failure can't cause another.** When a query fails on a `system.error` event, that event is skipped and nothing is inserted.
- **An `ALTER` applies the new query to events that are waiting.** One that it fails on is skipped the same way.

Whether a key is parked right now is state, shown in `system.keys`. There is no "resumed" event.

## Targets and workers

Targets copy the shape of Postgres foreign data wrappers. There, a wrapper is the code plus its option validator, and a server is a named, typed instance of it. GitHub Actions self-hosted runners have the same shape operationally: a stable identity, with machines that come and go behind it.

| | what it is | created by |
| --- | --- | --- |
| `TARGET TYPE` | a kind of target, with typed option schemas | worker code, with `IF NOT EXISTS` on connect |
| `TARGET` | a stable, named, typed destination with its options filled in | a person or an agent |
| worker | a process that serves targets | not a resource. It connects, and its config names the targets or types it serves |

```sql
CREATE TARGET TYPE IF NOT EXISTS codex VERSION 1
  TARGET OPTIONS (repo_path TEXT NOT NULL, sandbox TEXT DEFAULT 'workspace-write', model TEXT)
  SUBSCRIPTION OPTIONS (prompt TEXT NOT NULL, thread_id TEXT);

CREATE TARGET TYPE IF NOT EXISTS claude VERSION 1
  TARGET OPTIONS (repo_path TEXT NOT NULL, allowed_tools TEXT[],
                  permission_mode TEXT DEFAULT 'dontAsk', model TEXT)
  SUBSCRIPTION OPTIONS (prompt TEXT NOT NULL, thread_id TEXT);

CREATE TARGET TYPE IF NOT EXISTS pi VERSION 1
  TARGET OPTIONS (repo_path TEXT NOT NULL, tools TEXT[], model TEXT)
  SUBSCRIPTION OPTIONS (prompt TEXT NOT NULL, thread_id TEXT);

CREATE TARGET TYPE IF NOT EXISTS langgraph VERSION 2
  TARGET OPTIONS (deployment_url TEXT NOT NULL, assistant TEXT NOT NULL)
  SUBSCRIPTION OPTIONS (input_map JSONB, context JSONB, thread_id TEXT);

CREATE TARGET langgraph_codex TYPE codex
  OPTIONS (repo_path = '/workspace/langgraph', sandbox = 'workspace-write');

CREATE TARGET call_notes_agent TYPE langgraph
  OPTIONS (deployment_url = 'https://call-notes.example.langgraph.app', assistant = 'call-notes');
```

The target's name is its identity. You can swap, scale or move the workers behind it without touching a subscription. `ALTER TARGET` changes its options for every subscription that delivers to it: the ones it names, and `NULL` puts one back to its default.

A target type changes by being created again with a higher `VERSION`, which has to accept the options that targets and subscriptions already set. With `IF NOT EXISTS`, a version that's already there or older is left alone, so old and new workers can connect in any order. A type or a target in use can't be dropped.

### A worker's life

1. **Connect** to the layer (workers dial in), and declare its target type.
2. **Watch the catalog.** Every DDL statement inserts a catalog event. The worker tails `system.subscription.*` and `system.target.*` for the targets it serves. A tail has no lease, so every instance sees every change.
3. **Open a tunnel per subscription** that delivers to one of its targets. A tunnel is a leased consume loop, and instances of the same target split the keys between them. On `altered`, the worker reloads; on `dropped`, it closes the tunnel.
4. **Deliver.** For each lease: start a run on its thread, with the lease token, and ack as soon as the harness has accepted it. Stay until the run ends if it uses the token, or if the worker is what makes the thread's runs take turns.

```python
async def deliver(sub, lease):
    thread = thread_id(lease)                                                  # the SDK's
    async with turns.take(thread):                                             # one turn at a time
        session = sessions.get(thread) or codex.start_thread()                 # worker-local state
        sessions.put(thread, session.id)
        turn = await codex.start_turn(session, lease.options["prompt"], lease.events,
                                      cwd=sub.target.options["repo_path"],
                                      mcp={"switchboard": layer.mcp(token=lease.token)})
        await lease.ack()                                                      # Codex has the events
        await turn.end()

await serve(layer, deliver, type="codex")
```

`serve` is the SDK's, and does steps 2 and 3. When `deliver` raises or returns without an ack, that's a failed attempt, with the exception as its `error`. The lease, and after the ack the token, is extended for as long as `deliver` runs. If the lease is lost before the ack, `deliver` is cancelled, because another worker may have the key. Nothing cancels it after the ack. A worker that's stopped gives back the keys it hasn't acked, which isn't a failed attempt, and waits for the runs it has.

| target type | thread | one delivery | accepted when |
| --- | --- | --- | --- |
| `codex` | a Codex thread. Codex picks its id, so the worker keeps a map from ours | one turn, with the events and `prompt`, in `repo_path` | the turn starts |
| `claude` | a Claude Agent SDK session with that id, created if missing | one query, with the events and `prompt`, in `repo_path`, using the target's `allowed_tools` and `permission_mode` | the session starts |
| `pi` | a Pi session with that id, created if missing | one prompt, with the events and `prompt`, in `repo_path`, using the target's `tools` | the agent starts |
| `langgraph` | the thread with that id, created if missing | a run on `assistant`, with `multitask_strategy: "enqueue"` | the deployment has created the run |

- **`input_map` is a template of a LangGraph run's input.** `"$*"` stands for all of the delivery's events, and `"$name"` for a column of the newest one. Anything else is itself. Without an `input_map`, the input is `{"events": [...]}`. `context` is a template of the run's context in the same way, to which the worker adds the lease's token.
- **A redelivery can find a run already started**, when a worker died before its ack. The `langgraph` worker checks: each run's metadata has the positions it was given. The other harnesses have nothing to check, so there the run's repeated.
- **Sessions are worker state.** Where the harness accepts a caller-chosen id, nothing is stored.
- **There's no result event.** What matters about a run, the agent writes itself as its own events, and they carry `_in_response_to`. Chaining subscribes to those, or to world facts such as the PR push arriving from the attached GitHub server.

```sql
-- Codex, while fixing the check:
INSERT INTO agent.ci_fixer.fix_pushed (repo, number, sha, summary)
VALUES ('langchain-ai/langgraph', 9945, 'c0ffee1', 'Pinned the fixture that raced.');

-- Claude reviews every fix
CREATE SUBSCRIPTION review_fixes AS
  SELECT * FROM agent.ci_fixer.fix_pushed
  PARTITION BY repo, number
  DELIVER TO langgraph_claude_reviewer
  WITH (prompt = 'Review this fix. Blocking issues only.');
```

- **Availability:** `SHOW TARGETS` lists each target with its type, the workers serving it, and its backlog. A target with no live workers just builds a backlog. `workers_online` counts the workers that took or extended a lease for it, or asked for one, in the last minute.

### Threads

A thread is where a run's history is: a LangGraph thread, or a session of Codex, Claude or Pi. `PARTITION BY` groups events for delivery, and the option `thread_id` says where they go. The worker creates a thread that doesn't exist yet. The SDKs work out its id, a UUID because that's what harnesses take:

| `thread_id` | the thread's id |
| --- | --- |
| a UUID | itself, so a subscription can go on with a thread something else started |
| any other text | `uuid5(uuid5(NAMESPACE_URL, "switchboard:"), text)`, the same in every subscription, so several can share one |
| not set | `uuid5(uuid5(NAMESPACE_URL, "switchboard:<origin>"), key)`, the key's own |

A lease is on a key and ends with the ack, so a thread can get a delivery while it still has a run going. LangGraph queues runs itself. Codex, Claude and Pi don't, so their workers hold a delivery back until the thread is free. That holds within one worker process: two processes that serve the same target can still open one session at once, since a key's next event can go to the other process while a run is going.

## Projections

A **projection** is durable state, and its **projector** maintains it. The projector holds its own internal subscription, which isn't listed in `system.subscriptions` and has one position: no keys, leases or parking. It advances that position in the same transaction as each state write, so a projection reflects every event exactly once. `GROUP BY` names the projection's rows. It isn't a delivery key.

```sql
-- PR state: an ordered reduce, applied in _position order
CREATE PROJECTION pr_state AS
  SELECT repo, number,
         LATEST_BY_POSITION(_event) AS last_event,
         COLLECT_SET(reviewer)      AS reviewers
  FROM github.pr.opened, github.review.requested, github.pr.merged, github.pr.closed
  GROUP BY repo, number;

-- a join: open PRs with another agent's triage verdict
CREATE PROJECTION triaged_open_prs AS
  SELECT p.repo, p.number, t.severity, t.reason
  FROM pr_state p
  JOIN agent.triage.pr_triaged t ON t.repo = p.repo AND t.number = p.number
  WHERE p.last_event NOT IN ('github.pr.merged', 'github.pr.closed');

-- conversation memory: a Slack thread split into sessions at 30-minute gaps
CREATE PROJECTION slack_sessions AS
  SELECT channel, thread_ts, WINDOWSTART AS started, COLLECT_LIST(text) AS messages
  FROM slack.message.posted
  WINDOW SESSION (30 MINUTES)
  GROUP BY channel, thread_ts;
```

```sql
SELECT * FROM pr_state WHERE number = 9945;                          -- now
SELECT * FROM pr_state AS OF POSITION 1849302 WHERE number = 9945;    -- as it was then
SELECT * FROM pr_state WITH (MIN_POSITION = 1850000);                 -- wait until caught up
```

A fold the built-ins can't express is an aggregate: a state and a pure step function, in Postgres's `CREATE AGGREGATE` shape. The projector keeps one state per group, and applies the step only to new events.

```sql
CREATE AGGREGATE pr_lifecycle(e github.*) (
  STATE = jsonb,
  INIT  = '{"status": "none"}',
  STEP  = $$ CASE e._event
              WHEN 'github.pr.opened' THEN jsonb_set(state, '{status}', '"open"')
              WHEN 'github.pr.merged' THEN jsonb_set(state, '{status}', '"merged"')
              ELSE state END $$
);  -- pure SQL: no I/O, no clock, no randomness
```

- **One position per projection, not per group.** Every row reflects the same `_position`, so `AS OF POSITION` is a consistent snapshot, and joins between projections line up. A `SELECT` over projections that are at different positions reads everything as of the first of them.
- **One that reads another shares its rows.** They move on together, in one transaction, so they're always at one position. Projections with nothing in common move on their own. A new projection over one that's already there reads the log from the start with a copy of it, and drops the copy once it has caught up.
- **Changing one is a rebuild.** `ALTER PROJECTION … AS SELECT` bumps the version. Its old rows go, and it's built again from `0`. A change to the events or projections it reads rebuilds it too, if that could change its rows.
- **It isn't read while it's rebuilding.** That lasts until it has read up to the statement that defined or changed it, and the first build is no different. A `SELECT` on it is an error that names the projection and says how far it is. One with `MIN_POSITION` waits instead, and `AS OF POSITION` still works, because it reads the log.
- **Failure.** A fold that errors, or an event that can't be upcast, stops the projection at that position, with `status` and `error` shown in `system.projections`, and a `system.error` in the log. Its rows up to there can still be read, unless it was rebuilding. The projections that read it stop at the same position, with an `error` that names it, and the ones it reads go on. That's one failure, so only the one that failed is in `system.error`. The fix is `ALTER PROJECTION` with a query that handles the bad data. There is no skip, because a projection that skipped an event couldn't be rebuilt to the same result.
- **Perfect memory.** Every row has a `_sources` column holding the positions it was folded from, so `SELECT * FROM log WHERE _position = ANY(row._sources)` returns the exact raw events. `AS OF POSITION` shows what could have been known at any earlier point.
- **`AS OF POSITION` rereads the log.** It works the rows out from the events up to `n`, by today's definitions, so it's slower than reading the rows kept. A position the log hasn't got to is an error.
- **`MIN_POSITION` waits.** The read waits until the projections in it have read up to `n` and aren't rebuilding, so a writer sees its own events. After 30 seconds, or if one has stopped, it's an error.
- **A call that writes reads projections as they were.** A projection reads only what's committed, so it doesn't have the call's own events yet. One that the call defined or rebuilt has read nothing, so it can't be read there at all, and a `MIN_POSITION` that the log hadn't got to when the call started is an error at once. For both, read it in the next call. `AS OF POSITION` reads the log, so it works in the same call and has the call's events.
- **LLM summaries are events, not projections.** They aren't deterministic. An agent inserts its summary as an event, and projections can join over it.

### Groups, windows and joins

These work in any `SELECT`, over events or projections. A projection adds a few limits, because it has to keep its rows up one event at a time.

| aggregate | gives |
| --- | --- |
| `count(*)`, `count(x)` | how many rows, or how many where `x` isn't NULL |
| `sum(x)`, `min(x)`, `max(x)` | integers sum to `BIGINT`. Text is ordered by its bytes |
| `latest_by_position(x)` | the last `x` that isn't NULL, in `_position` order |
| `collect_list(x)`, `collect_set(x)` | an array of the `x` that aren't NULL: all in order, or each once and sorted. A list of `JSONB` is a `JSONB` array |
| `name(*)` | a `CREATE AGGREGATE`, which folds whole events in `_position` order |

- **Aggregates go in `SELECT`, `HAVING` and `ORDER BY`.** `WHERE` is applied before grouping, and `HAVING` after. Without `GROUP BY` there's one group, even of no rows.
- **`WINDOW SESSION (d)`** splits each group of events where nothing happened for longer than `d`. It goes by `_occurred_at`, or `_recorded_at` where that's NULL. An event that arrives late can join two sessions into one. `WINDOWSTART` is when the session's first event happened.
- **A query has one `JOIN`,** inner or left. `ON` takes `=` between the two sides, joined by `AND`; other conditions go in `WHERE`. A projection can join another that joins.
- **`*` can't be used** with `GROUP BY` or `JOIN`. Views can't be grouped or joined.
- **In a projection:** `GROUP BY` folds events, not another projection's rows. There's no `DISTINCT`, `HAVING`, `ORDER BY`, `LIMIT` or `OFFSET`, no view, and no column whose name starts with `_`.
- **An aggregate's `STEP`** is an expression in a string. It reads `state` and the event's columns, and has to have the state's type. `jsonb_set(json, '{path}', value)` and `to_jsonb(value)` are as in Postgres. An aggregate can't be altered or dropped, so a changed one gets a new name.
- **What's in use stays.** A statement that would break a projection or an aggregate is refused.
- **Rows come in the order of their first event,** unless `ORDER BY` says otherwise.

## Live reads

`GET /live?sql=<SELECT>` answers with the query's rows, and keeps answering as they change. A UI can show a projection with it, and needs no backend of its own.

- **One `SELECT`, nothing else.** Any other statement is refused, and so is a second one. It can read events, `log` and projections, with everything a `SELECT` can do. It can't read a `system.*` view, because leases and workers change those without an event.
- **The answer is a stream of server-sent events.** Each one's data is a whole result, `{"rows": […], "truncated": false}`, with the same limit of 1000 rows. The first comes at once.
- **It sends a result only when it differs from the last one.** The query runs again when the log moves, or, if it reads projections, once they have. Several changes in a row can come as one result.
- **It reads what any `SELECT` reads.** While a projection is rebuilding, nothing comes, and then its new rows do. A live read that starts then gets status 503.
- **There's no cursor.** A client that connects again gets the rows as they are then. The stream ends when the service stops, or when the query can't be run any more, such as after `DROP PROJECTION`.
- **A query that can't run is status 400, with the reason as text.** Status 503 means a projection is rebuilding or the layer couldn't read its database, so try again.
- **A web page needs an allowed origin.** The service's configuration lists them, and the list is empty by default. A request whose `Origin` isn't on it is refused with status 403. A request without an `Origin` is answered: it isn't from a page, or it's one whose answer the browser keeps from the page.

An allowed origin gets live reads only, never `run_statement` or the worker protocol. There's no login: any page on that origin can read everything in the log.

## System objects

There are two kinds. **System events** are ordinary events in the reserved `system.` namespace, and only the layer writes them. **System views** are read-only state derived from the log.

```sql
-- catalog: one per DDL statement
CREATE EVENT system.subscription.created VERSION 1 (
  name TEXT NOT NULL, query TEXT NOT NULL, partition_by TEXT[],
  deliver_to TEXT NOT NULL, options JSONB, option_columns JSONB,
  coalesce_after INTERVAL, max_attempts INT NOT NULL,
  retry_after INTERVAL NOT NULL, retry_up_to INTERVAL NOT NULL, from_position BIGINT,
  origin TEXT, origin_key TEXT
);
CREATE EVENT system.subscription.altered VERSION 1 (/* same columns */);
CREATE EVENT system.subscription.dropped VERSION 1 (name TEXT NOT NULL);
--   likewise system.event.*, system.projection.*, system.target.*, system.target_type.*,
--   system.aggregate.created, and system.mcp_server.attached / altered / detached

-- the schedule of a subscription that reads CRON(…) came up
CREATE EVENT system.cron.ticked VERSION 1 (
  schedule TEXT NOT NULL, time_zone TEXT NOT NULL, scheduled_at TIMESTAMPTZ NOT NULL
);

-- something failed while the layer was working by itself
CREATE EVENT system.error VERSION 1 (
  kind TEXT NOT NULL, name TEXT NOT NULL, outcome TEXT NOT NULL,
  code TEXT NOT NULL, error TEXT NOT NULL,
  position BIGINT, event TEXT, event_id TEXT, key TEXT, payload JSONB,
  positions BIGINT[], attempts INT, parked BOOLEAN
);
```

**Every failure the layer meets by itself is one `system.error`.** `kind` and `name` say what failed, `outcome` is what came of it, `code` says why, for queries to go by, and `error` is the message, for people. The other columns are the event it failed on, as far as they apply: `position` if it's in the log, or `event_id` (the sender's id) and `payload` (the whole message) if it isn't. A delivery that failed has the `positions` of its events, the `attempts` that failed so far, and whether that `parked` the key.

| `kind` | `outcome` | what happened |
| --- | --- | --- |
| `mcp_server` | `event_skipped` | the server sent an event that couldn't be stored |
| `mcp_server` | `retrying` | the server can't be reached, or broke off. The layer goes on trying |
| `mcp_server` | `stopped` | the server refused a listener for good, or the layer can't listen to it |
| `mcp_server` | `events_missed` | the server says it skipped events, or no longer has the ones after the cursor |
| `mcp_server` | `refresh_failed` | an automatic refresh couldn't be made |
| `subscription` | `event_skipped` | the query failed on an event, or a `NOT NULL` option got NULL from it |
| `subscription` | `delivery_failed` | an attempt failed: the worker said so, or its lease ran out |
| `projection` | `stopped` | the query failed on an event |
| `projection` | `retrying` | it couldn't be read forward for another reason. The layer goes on trying. Projections that share rows move on together, so one stands for all of them |
| `service` | `retrying` | the layer couldn't do one of its own jobs, such as while Postgres was down. `name` is the job: `leases`, `cron`, `projections` or `mcp_servers` |

- **`code` is a SQLSTATE,** the one Postgres raised or would have: `22P02` for a cast of text that isn't a number, `23502` for NULL in a `NOT NULL`. An event from an MCP server that isn't in the protocol's shape is `08P01`. A failure that no standard code fits gets one of our own, starting with `SB`, a class the SQL standard leaves to implementations. A published code never changes its meaning. The reference lists them.
- **There's one for each failure, not for each retry.** An outage is recorded when it starts, and again only if it fails in a new way or after it worked. Each attempt at a delivery is a failure of its own.
- **It's in the transaction of what it describes,** such as the skip, so neither is there without the other. If the failure undid that transaction, or Postgres was down, it's written right after, and `_occurred_at` says when an outage of the layer's own began.
- **Recording never stops anything.** What failed is retried, skipped or stopped as it would be without the record. A payload that can't be stored is NULL, and `error` says so.
- **A failure on a `system.error` isn't recorded,** because that could go on for ever. So a supervisor whose own deliveries fail is only in `system.keys`.
- **It holds no credentials.** A token that a server quotes is replaced by `<hidden>`.
- **A statement that's refused isn't one.** Whoever ran it gets the error.

| view | one row per | adds |
| --- | --- | --- |
| `system.events`, `system.subscriptions`, `system.targets`, `system.target_types` | live resource | its current definition. `system.subscriptions` also has `origin` and `origin_key`, and `system.targets` has `workers_online` and `backlog` |
| `system.projections` | projection | `position, lag, status` (`running`, `rebuilding`, `stopped`), `error`. It's `rebuilding` until it has read up to the statement that last changed it |
| `system.mcp_servers` | listener | `server, event, cursor, last_append, status` (`starting`, `listening`, `retrying`, `stopped`), `error, last_gap, last_skip, skipped_id, skip_reason, refresh_error` |
| `system.keys` | (subscription, key) | `position, lag, leased_by, leased_until, attempts, retry_at, status` (`idle`, `leased`, `parked`) |

`position` in `system.keys` is the last event the key got past, `lag` counts the ones waiting, and `attempts` counts the failed deliveries of the next one. `retry_at` is when that's tried again, and NULL if the key isn't waiting to. `SHOW TARGETS` is `SELECT * FROM system.targets`, and the other views have the same shorthand.

Workers write no events of their own. The worker protocol changes only lease state, which `system.keys` shows.

## Where it runs

The layer holds no harness credentials and never calls a harness: workers dial in. Its only outbound connections are listeners to attached MCP servers.

- **LangGraph** checkpoints, threads and stores are unchanged. A subscription decides how events are grouped and which thread they go to.

## Where the ideas come from

| from | taken |
| --- | --- |
| ksqlDB | push vs pull queries, persistent queries as resources, `PARTITION BY`, ordered aggregates, session windows, stream–table joins. The dialect only, since ksqlDB itself is Kafka-bound and source-available |
| Postgres | the base dialect, `CREATE AGGREGATE`, foreign data wrappers as the model for target types and targets, and the v0 store |
| Event sourcing (EventStoreDB, Marten) | upcasters, projectors with checkpoints, rebuilds from the log |
| SQS, Redis Streams, JetStream | take / ack leases, redelivery on expiry, attempt limits |
| Erlang/OTP | a key as a mailbox, spawn on first message, let-it-crash, supervisors as subscriptions on `system.error` |
| GitHub Actions runners | stable identities served by machines that come and go |
| Datomic, XTDB | `AS OF POSITION` |
| DCB | conditional appends, deferred in favor of `UNIQUE` |
| MCP Events (SEP-3415) | producers to attach, and a read-only surface |
