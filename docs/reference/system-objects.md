---
title: System objects
description: The columns every event has, the views of what exists now, and the events that Switchboard writes itself.
---

## System columns

Every event has these, whatever its type:

| column | type | |
| --- | --- | --- |
| `_position` | `BIGINT` | its place in the log |
| `_event` | `TEXT` | its type's name |
| `_version` | `INT` | the version it was written with |
| `_id` | `TEXT` | its id, unique for each `_appended_by` |
| `_occurred_at` | `TIMESTAMPTZ` | when it happened, if the writer said |
| `_recorded_at` | `TIMESTAMPTZ` | when it was added |
| `_appended_by` | `TEXT` | who added it: the caller's name, the run's target, or `switchboard` |
| `_in_response_to` | `TEXT[]` | the `_id`s of the events that led to it |

## Views

Views show how things are now, and `system.deliveries` the last days too. You can only read them.

| shorthand | the same as |
| --- | --- |
| `SHOW EVENTS` | `SELECT * FROM system.events` |
| `SHOW MCP SERVERS` | `SELECT * FROM system.mcp_servers` |
| `SHOW TARGET TYPES` | `SELECT * FROM system.target_types` |
| `SHOW TARGETS` | `SELECT * FROM system.targets` |
| `SHOW SUBSCRIPTIONS` | `SELECT * FROM system.subscriptions` |
| `SHOW KEYS` | `SELECT * FROM system.keys` |
| `SHOW DELIVERIES` | `SELECT * FROM system.deliveries` |
| `SHOW PROJECTIONS` | `SELECT * FROM system.projections` |

Use the long form to pick columns or filter:

```sql title="Keys that need attention"
SELECT subscription, key, lag, attempts FROM system.keys WHERE status = 'parked';
```

Views can't be joined or grouped.

### system.events

| column | |
| --- | --- |
| `name`, `version` | the event type and its latest version |
| `definition` | the `CREATE EVENT` for that version |

### system.mcp_servers

One row for each event type of each attached server.

| column | |
| --- | --- |
| `server`, `event` | the server's name, and the event type |
| `status` | `starting`, `listening`, `retrying` or `stopped` |
| `error` | what went wrong, if something did |
| `cursor` | where the listener is in the server's events |
| `last_append` | when it last added an event |
| `last_gap` | when the server last said that it skipped some |

### system.target_types

`name`, `version` and `definition`, as for events.

### system.targets

| column | |
| --- | --- |
| `name`, `type`, `options` | the target, with defaults filled in |
| `subscriptions` | the subscriptions that deliver to it |
| `workers_online` | workers that asked for its events, or took or extended a lease, in the last minute |
| `backlog` | events that wait to be delivered |

### system.subscriptions

| column | |
| --- | --- |
| `name`, `query`, [`sources`](#sources), `partition_by`, `coalesce_after`, `max_attempts`, `retry_after`, `retry_up_to`, `deliver_to`, `options`, `option_columns` | its definition. `option_columns` has the options that come from the event, each with its column. For those, `options` shows the default |
| `origin`, `origin_key` | the subscription and key it belongs to, if it was made with `DELIVER TO CURRENT` |

### system.keys

One row for each key of each subscription.

| column | |
| --- | --- |
| `subscription`, `key` | the key, [as text](sql/subscriptions.md#keys-as-text) |
| `status` | `idle`, `leased` or `parked` |
| `position` | the last event it got past |
| `lag` | how many events wait |
| `attempts` | failed deliveries of the next event |
| `retry_at` | when that event is tried again, if the key is [waiting to](worker-protocol.md#failed-attempts) |
| `leased_by`, `leased_until` | the worker that has it, and until when |

### system.deliveries

One row for each time a worker took a key. A delivery is kept until 7 days after it ends.

| column | |
| --- | --- |
| `subscription`, `key` | the key, [as text](sql/subscriptions.md#keys-as-text) |
| `started_at` | when the worker took it |
| `positions` | where its events are in the log |
| `attempt` | 1 on the first try |
| `target`, `worker` | whom it was for, and the worker that took it |
| `acked_at` | when the harness had the events. The run goes on after that |
| `ended_at`, `outcome` | when and how it ended. NULL while it's going |
| `error` | what the worker said went wrong |

| `outcome` | |
| --- | --- |
| `done` | it was acked, and the run ended without an error |
| `failed` | the worker gave an error. If `acked_at` is NULL, the events are delivered again. Otherwise the run failed later, and they aren't |
| `released` | the worker gave it back before the ack, such as when it was stopping |
| `expired` | its lease or its run ran out, such as when the worker died |
| `dropped` | its subscription was dropped before the ack |

The LangGraph worker is done as soon as LangGraph has the run, so for its deliveries `done` doesn't say how the run went.

```sql title="What went wrong lately?"
SELECT started_at, subscription, key, attempt, acked_at, error
FROM system.deliveries
WHERE outcome IN ('failed', 'expired')
ORDER BY started_at DESC
LIMIT 20;
```

### system.projections

| column | |
| --- | --- |
| `name`, `version`, `query`, [`sources`](#sources) | its definition |
| `status` | `running`, `rebuilding` or `stopped` |
| `position`, `lag` | how far it has read, and how many positions are left. While it's rebuilding, `position` is that of the rows you get |
| `error` | why it stopped |

### Sources

`sources` in `system.subscriptions` and `system.projections` is a `TEXT[]` of what the query reads, each written as in the query. A join has both of its sides.

| source | is |
| --- | --- |
| `github.push`, `github.push@1` | an event type. Its name always has a dot in it |
| `github.*` | every event type under that name |
| `log` | every event |
| `CRON('0 9 * * *', 'UTC')` | a [schedule](sql/subscriptions.md#cron) |
| `open_prs` | a projection. Its name never has a dot in it |

```sql title="What reads the whole log?"
SELECT name, query FROM system.subscriptions WHERE 'log' = ANY(sources);
```

## Events

Switchboard writes an event for each statement that creates or changes something. They're in the log like any others, so you can read them and subscribe to them:

```sql title="Who changed what?"
SELECT _recorded_at, _appended_by, _event, data
FROM system.*
ORDER BY _position DESC
LIMIT 20;
```

| event | columns |
| --- | --- |
| `system.event.created`, `.altered` | `name`, `version`, `definition` |
| `system.mcp_server.attached`, `.altered` | `name`, `url`, `definition`, `events` |
| `system.target_type.created`, `.altered` | `name`, `version`, `definition` |
| `system.target.created`, `.altered` | `name`, `type`, `options` |
| `system.subscription.created`, `.altered` | `name`, `query`, `partition_by`, `deliver_to`, `options`, `option_columns`, `coalesce_after`, `max_attempts`, `retry_after`, `retry_up_to`, `from_position`, `origin`, `origin_key` |
| `system.projection.created`, `.altered` | `name`, `version`, `definition` |
| `system.aggregate.created` | `name`, `definition` |
| `system.event.dropped`, and `.dropped` for a target type, target, subscription or projection | `name` |
| `system.mcp_server.detached` | `name` |
| `system.cron.ticked` | `schedule`, `time_zone`, `scheduled_at` |
| `system.key.parked` | `subscription`, `key`, `positions`, `error`, `attempts` |
| `system.query.failed` | `subscription`, `position`, `event`, `key`, `error` |

`system.query.failed` means that a subscription skipped the event at `position`, of the type `event`, because its query [failed on it](sql/subscriptions.md#events-the-query-fails-on), or it had NULL for a `NOT NULL` option. `key` is NULL if the `WHERE` or `PARTITION BY` failed. If it fails on a `system.query.failed` event itself, that's skipped without another.

`system.cron.ticked` is a time that the schedule of [`FROM CRON(…)`](sql/subscriptions.md#cron) came up. There's one for each schedule, time zone and time, and only while a subscription uses the schedule. `scheduled_at` and `_occurred_at` are that time, and `_recorded_at` is when it was written.

`_appended_by` is whoever ran the statement, except for `system.cron.ticked`, `system.key.parked` and `system.query.failed`, which are by `switchboard`.

There's no event for a delivery that worked, or for a key that was resumed. `system.keys` has the current state, and `system.deliveries` what was delivered in the last 7 days.
