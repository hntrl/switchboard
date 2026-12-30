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
| `last_skip`, `skipped_id`, `skip_reason` | the last event that couldn't be stored: when, its id at the server, and why. [`system.error`](#systemerror) has them all |
| `refresh_error` | why the last automatic refresh of the server failed, if it did |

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
| `name`, `query`, `partition_by`, `coalesce_after`, `max_attempts`, `retry_after`, `retry_up_to`, `deliver_to`, `options`, `option_columns` | its definition. `option_columns` has the options that come from the event, each with its column. For those, `options` shows the default |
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

### system.projections

| column | |
| --- | --- |
| `name`, `version`, `query` | its definition |
| `status` | `running`, `rebuilding` or `stopped`. One that's [rebuilding](sql/projections.md#while-one-is-rebuilding) can't be read yet |
| `position`, `lag` | how far it has read, and how many positions are left |
| `error` | why it stopped: the event its query failed on, or the projection it reads that did |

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
| `system.mcp_server.attached`, `.altered` | `name`, `url`, `definition`, `events`, `has_token` |
| `system.target_type.created`, `.altered` | `name`, `version`, `definition` |
| `system.target.created`, `.altered` | `name`, `type`, `options` |
| `system.subscription.created`, `.altered` | `name`, `query`, `partition_by`, `deliver_to`, `options`, `option_columns`, `coalesce_after`, `max_attempts`, `retry_after`, `retry_up_to`, `from_position`, `origin`, `origin_key` |
| `system.projection.created`, `.altered` | `name`, `version`, `definition` |
| `system.aggregate.created` | `name`, `definition` |
| `system.event.dropped`, and `.dropped` for a target type, target, subscription or projection | `name` |
| `system.mcp_server.detached` | `name` |
| `system.cron.ticked` | `schedule`, `time_zone`, `scheduled_at` |
| `system.error` | `kind`, `name`, `outcome`, `code`, `error`, `position`, `event`, `event_id`, `key`, `payload`, `positions`, `attempts`, `parked` |

`system.cron.ticked` is a time that the schedule of [`FROM CRON(…)`](sql/subscriptions.md#cron) came up. There's one for each schedule, time zone and time, and only while a subscription uses the schedule. `scheduled_at` and `_occurred_at` are that time, and `_recorded_at` is when it was written.

`_appended_by` is whoever ran the statement, except for `system.cron.ticked` and `system.error`, which are by `switchboard`.

There's no event for a delivery that worked, for a server or projection that recovered, or for a key that was resumed. The views have the current state.

### system.error

Every failure that Switchboard meets while it works by itself. An error in a statement you run isn't here: you get that back.

```sql title="What went wrong lately?"
SELECT _recorded_at, kind, name, outcome, code, error
FROM system.error
ORDER BY _position DESC
LIMIT 20;
```

| `kind` | `outcome` | what happened |
| --- | --- | --- |
| `mcp_server` | `event_skipped` | the server sent an event that [couldn't be stored](../guide/mcp-servers.md#check-that-its-listening) |
| `mcp_server` | `retrying` | the server can't be reached, or broke off. Switchboard goes on trying, and carries on from the same place |
| `mcp_server` | `stopped` | the server refused a listener for good, or Switchboard can't listen to it. `REFRESH` or a restart tries again |
| `mcp_server` | `events_missed` | the server says that it skipped events, or no longer has the ones after the listener's place |
| `mcp_server` | `refresh_failed` | an [automatic refresh](../guide/mcp-servers.md#keep-it-up-to-date) couldn't be made, and changed nothing |
| `subscription` | `event_skipped` | the query [failed on an event](sql/subscriptions.md#events-the-query-fails-on), or a `NOT NULL` option got NULL from it |
| `subscription` | `delivery_failed` | an [attempt failed](worker-protocol.md#failed-attempts): the worker said so, or its lease ran out |
| `projection` | `stopped` | the query [failed on an event](sql/projections.md#when-one-stops). The projections that read it stop too, without one of their own |
| `projection` | `retrying` | it couldn't be brought up to date for another reason, such as a full disk. Switchboard goes on trying. Projections that read each other move on together, so one stands for all of them |
| `service` | `retrying` | Switchboard couldn't do one of its own jobs, such as while Postgres was down. It's written once that's over |

There's one for each failure, not for each retry: an outage is recorded when it starts, and again only if the error changes or it fails after it had worked. Each attempt at a delivery has its own.

| column | |
| --- | --- |
| `name` | the server, subscription or projection. For a `service`, the job: `leases`, `cron`, `projections` or `mcp_servers` |
| `code` | why it failed, as a [SQLSTATE](#error-codes) |
| `error` | the message |
| `event` | the type of the event it failed on |
| `position` | where that event is, if it's in the log |
| `key` | the subscription's key, unless the `WHERE` or `PARTITION BY` failed |
| `event_id`, `payload` | the sender's id for it and the whole message, if it isn't in the log |
| `positions` | the events of a delivery that failed |
| `attempts` | how often that delivery has failed so far |
| `parked` | whether that was its last attempt, so the key parked |

`_occurred_at` is when an outage of a `service` began. For the others it's NULL, as `_recorded_at` is close enough.

`payload` is NULL if it can't be stored either, and `error` says so. If the server quotes its own token, that's replaced by `<hidden>`.

#### Error codes

`code` is a [Postgres error code](https://www.postgresql.org/docs/current/errcodes-appendix.html). Go by this rather than `error`, whose wording can change: a code never changes what it means.

| code | condition | what it means here | what to do |
| --- | --- | --- | --- |
| `08001` | `sqlclient_unable_to_establish_sqlconnection` | Switchboard can't connect to an MCP server or to Postgres | check the server's `url`, and that it's up |
| `08004` | `sqlserver_rejected_establishment_of_sqlconnection` | an MCP server answered with an error | see `error` for what it said |
| `08006` | `connection_failure` | the connection to an MCP server or to Postgres broke, or went quiet for too long | nothing, if it recovers |
| `08P01` | `protocol_violation` | an MCP server sent something that isn't in the protocol's shape, such as an event without an `eventId` | tell whoever runs the server. `payload` has the event, if it was one |
| `0A000` | `feature_not_supported` | an MCP server doesn't support MCP Events or a way to deliver them, or it needs webhooks and there's [no public URL](../guide/running-the-server.md#receive-webhooks) | set `--public-url`, or detach it |
| `22003` | `numeric_value_out_of_range` | a number doesn't fit its type | cast to a wider type, such as `BIGINT`, or fix it at the sender |
| `22004` | `null_value_not_allowed` | an array has NULL in it | fix it at the sender |
| `22007` | `invalid_datetime_format` | text that isn't a time or an interval | fix it at the sender, or filter it out in the query |
| `22008` | `datetime_field_overflow` | a time that doesn't exist, such as the 32nd | as for `22007` |
| `22012` | `division_by_zero` | the query or an `UPCAST` divided by zero | leave those events out: `WHERE n <> 0` |
| `22023` | `invalid_parameter_value` | an MCP server refused the arguments in `LISTEN` | detach it, and attach it with others |
| `22P02` | `invalid_text_representation` | a value of the wrong type: a cast that failed, or an event that doesn't fit its columns | fix it at the sender, or change the cast. If the MCP server's schema changed, `REFRESH` it |
| `22P05` | `untranslatable_character` | JSON with `\u0000` in it, which Postgres can't store | remove it at the sender |
| `23502` | `not_null_violation` | NULL in a column or option that's `NOT NULL` | give it a value: `coalesce(k, 'none')`, or a default for the option |
| `28000` | `invalid_authorization_specification` | an MCP server refused the token, or needs one | [change it](sql/mcp-servers.md#alter-mcp-server) |
| `2BP01` | `dependent_objects_still_exist` | a refresh would drop or change something that a subscription or projection reads | change that one first, and then `REFRESH` |
| `38000` | `external_routine_exception` | a worker couldn't start a run. `error` is what it said | fix the target or the harness. If it `parked`, `RESUME KEY` then tries again |
| `42000` | `syntax_error_or_access_rule_violation` | a refresh would define something that's not allowed | see `error` for which |
| `42704` | `undefined_object` | an MCP server no longer has an event type | `REFRESH` it, or detach it |
| `54000` | `program_limit_exceeded` | a value over one of Postgres's size limits, such as an id too long to index | send a shorter one |
| `SB001` | `lease_expired` | a worker took events and neither accepted nor released them in time, so it probably died | check that the worker is running, and its logs |
| `SB002` | `events_missed` | an MCP server has events that it won't send any more | look them up at the server, if they matter |

Any other comes straight from Postgres, and means what its list says: `22` is bad data, `53` a lack of disk or memory, `54` a size limit and `57` a Postgres that's stopping or starting. The ones that start with `SB` are Switchboard's own, for what no Postgres code fits.

Errors you get back from a statement don't have these codes. A worker or an MCP client gets a [JSON-RPC code](worker-protocol.md#errors).

You can subscribe to these like any event. If your query or its delivery fails on one, that isn't recorded, so it can't go on for ever. `system.keys` shows whether such a key parked.
