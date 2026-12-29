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

Views show how things are now. You can only read them.

| shorthand | the same as |
| --- | --- |
| `SHOW EVENTS` | `SELECT * FROM system.events` |
| `SHOW MCP SERVERS` | `SELECT * FROM system.mcp_servers` |
| `SHOW TARGET TYPES` | `SELECT * FROM system.target_types` |
| `SHOW TARGETS` | `SELECT * FROM system.targets` |
| `SHOW SUBSCRIPTIONS` | `SELECT * FROM system.subscriptions` |
| `SHOW KEYS` | `SELECT * FROM system.keys` |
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
| `name`, `query`, `partition_by`, `coalesce_after`, `max_attempts`, `deliver_to`, `options`, `option_columns` | its definition. `option_columns` has the options that come from the event, each with its column. For those, `options` shows the default |
| `origin`, `origin_key` | the subscription and key it belongs to, if it was made with `DELIVER TO CURRENT` |
| `error` | why it can't go on, if its query failed on an event |

### system.keys

One row for each key of each subscription.

| column | |
| --- | --- |
| `subscription`, `key` | the key, [as text](sql/subscriptions.md#keys-as-text) |
| `status` | `idle`, `leased` or `parked` |
| `position` | the last event it got past |
| `lag` | how many events wait |
| `attempts` | failed deliveries of the next event |
| `leased_by`, `leased_until` | the worker that has it, and until when |

### system.projections

| column | |
| --- | --- |
| `name`, `version`, `query` | its definition |
| `status` | `running`, `rebuilding` or `stopped` |
| `position`, `lag` | how far it has read, and how many positions are left. While it's rebuilding, `position` is that of the rows you get |
| `error` | why it stopped |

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
| `system.subscription.created`, `.altered` | `name`, `query`, `partition_by`, `deliver_to`, `options`, `option_columns`, `coalesce_after`, `max_attempts`, `from_position`, `origin`, `origin_key` |
| `system.projection.created`, `.altered` | `name`, `version`, `definition` |
| `system.aggregate.created` | `name`, `definition` |
| `system.event.dropped`, and `.dropped` for a target type, target, subscription or projection | `name` |
| `system.mcp_server.detached` | `name` |
| `system.key.parked` | `subscription`, `key`, `positions`, `error`, `attempts` |

Their `_appended_by` is whoever ran the statement, except for `system.key.parked`, which is by `switchboard`.

There's no event for a delivery that worked, or for a key that was resumed. `system.keys` has the current state.
