---
title: Subscriptions
description: CREATE, ALTER and DROP SUBSCRIPTION, RESUME KEY and SKIP EVENT.
---

A subscription is a queue of the events that match a query, delivered to a target. [The guide](../../guide/subscriptions.md) explains how to choose a key and deal with failures.

## CREATE SUBSCRIPTION

```sql title="Create a subscription"
CREATE EVENT ci.check.failed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
);

CREATE TARGET ci_fixer TYPE codex OPTIONS (repo_path = '/workspace/app');

CREATE SUBSCRIPTION fix_checks AS
  SELECT * FROM ci.check.failed WHERE name <> 'coverage'
  PARTITION BY repo, number
  COALESCE AFTER 30 SECONDS
  MAX ATTEMPTS 3
  RETRY AFTER 10 SECONDS UP TO 5 MINUTES
  DELIVER TO ci_fixer
  WITH (prompt = 'Fix the failed checks and push.')
  FROM POSITION 0;

INSERT INTO ci.check.failed (repo, number, name) VALUES ('acme/app', 101, 'unit tests');
```

The query is `SELECT … FROM … [WHERE …]`, over events, or [a schedule](#cron). It can't read projections or views, join or group. The clauses after it can be in any order:

| clause | | default |
| --- | --- | --- |
| `DELIVER TO name` | the target, or [`CURRENT`](#deliver-to-current) | required |
| `PARTITION BY a, b` | the key. Events with the same values are delivered in order, one delivery at a time | one key for everything |
| `COALESCE AFTER d` | wait until a key has been quiet for `d`, then deliver up to 1000 events at once | each event by itself |
| `MAX ATTEMPTS n` | failed deliveries before the key parks | 5 |
| `RETRY AFTER d UP TO e` | how long a key waits after a failed delivery: `d`, then twice as long each time, up to `e` | `RETRY AFTER 1 SECOND UP TO 1 MINUTE` |
| `WITH (name = value)` | the target type's subscription options, [each a constant or a column](#with) | the type's defaults |
| `FROM POSITION n` | where to start. `0` is the whole log | from now on |

A duration is a whole number of `SECONDS`, `MINUTES`, `HOURS` or `DAYS`. `1 SECOND` works too.

`UP TO` is optional, and can't be shorter than the first wait. Without it, the wait grows to a minute, or stays at `d` if that's longer. `RETRY AFTER 0 SECONDS` tries again at once.

### CRON

```sql title="Every weekday at 9:00 in Los Angeles"
CREATE SUBSCRIPTION morning_check AS
  SELECT * FROM CRON('0 9 * * 1-5', 'America/Los_Angeles')
  DELIVER TO ci_fixer
  WITH (prompt = 'Look for flaky checks, and fix the worst one.');
```

`CRON(schedule, time zone)` has an event for each time the schedule comes up. It's the only source of its subscription, and nothing else can read it. The time zone is an IANA name, and `UTC` if you leave it out.

The schedule is five fields with spaces between them:

| field | values |
| --- | --- |
| minute | `0` to `59` |
| hour | `0` to `23` |
| day of month | `1` to `31` |
| month | `1` to `12`, or `JAN` to `DEC` |
| day of week | `0` to `7`, or `SUN` to `SAT`. `0` and `7` are both Sunday |

- Each field is `*` for all of them, a value, a range such as `9-17`, or a step such as `*/15` or `9-17/2`. Commas make a list of any of these.
- If both the day of month and the day of week are set, a day that matches either one counts: `0 9 1 * MON` is the first of the month and every Monday.
- There are no seconds, no `@daily`, and no `L`, `W`, `#` or `?`.

Each time is one [`system.cron.ticked`](../system-objects.md#events) event with the columns `schedule`, `time_zone` and `scheduled_at`. All the subscriptions with the same schedule and time zone share it.

- **A new subscription** starts with the next time. So does one you alter to another schedule.
- **If Switchboard was down** when the schedule came up, there's an event for the last time it missed, as soon as it's back. There are none for the times before that.
- **When clocks change,** `30 2 * * *` still comes up once that day: when the clocks jump if they skip 2:30, and the first time if they repeat it. That goes for any schedule without a `*` or a step in its minute and hour. One that has them follows the clock, so `30 * * * *` comes up every hour.

### WITH

`WITH` takes [the options that the target's type declares](targets.md). Each is a constant, or a column of the event:

| `prompt =` | value |
| --- | --- |
| `'Fix it.'` | the same for every delivery |
| `task` | what the column `task` holds in the event that's delivered |
| `NULL`, or not set | the type's default |

- A column's type has to be the option's. To turn a number into text, select it as `number::TEXT AS n` and use `n`.
- NULL in the column counts as not set. If the option is `NOT NULL` and has no default, the event is [skipped](#events-the-query-fails-on).
- With `COALESCE AFTER`, a delivery can hold several events, so the column has to be one of `PARTITION BY`.

The types of the four workers here all have the option [`thread_id`](../../workers/overview.md#threads), which says which thread or session a delivery goes to.

### Keys as text

`system.keys`, `RESUME KEY` and workers use a key's text:

| `PARTITION BY` | key |
| --- | --- |
| one column | its value: `acme/app` |
| several | a JSON array: `["acme/app", 101]` |
| none, or NULL | the empty string |

A key over 512 bytes is cut to its first 100 characters and a hash.

### Events the query fails on

If the `SELECT`, `WHERE` or `PARTITION BY` fails on an event, such as a cast of text that isn't a number, that event is skipped. The same goes for one that [can't be upcast](events.md#events-that-cant-be-upcast), and one with NULL in a column that a `NOT NULL` option without a default uses. The others still go out, including the rest of its batch. Each one skipped is recorded as a [`system.error`](../system-objects.md#systemerror) event, with its position and the error:

```sql title="What was skipped, and why?"
SELECT name, position, event, key, code, error
FROM system.error
WHERE kind = 'subscription' AND outcome = 'event_skipped';
```

An `ALTER` that fixes the query applies from then on. To deliver what was skipped before that, create another subscription with `FROM POSITION`.

## ALTER SUBSCRIPTION

```sql title="Change the query and the prompt"
ALTER SUBSCRIPTION fix_checks AS
  SELECT * FROM ci.check.failed
  PARTITION BY repo, number
  DELIVER TO ci_fixer
  WITH (prompt = 'Fix the failed checks, push, and say what was wrong.');
```

State the whole definition. A clause you leave out goes back to its default. Each key keeps its place, and the new query applies from there. You can't change `PARTITION BY` or use `FROM POSITION`. For either one, create another subscription.

## DELIVER TO CURRENT

Inside a run that a worker started with a lease token, `CURRENT` is that run's own target and thread:

```sql title="From inside the run for pull request 101"
CREATE EVENT review.comment.posted VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL, body TEXT);

CREATE SUBSCRIPTION comments_on_101 AS
  SELECT * FROM review.comment.posted WHERE repo = 'acme/app' AND number = 101
  DELIVER TO CURRENT;
```

It takes no `PARTITION BY`. It has the options that the run was delivered with, except for the ones you set in `WITH`. Anywhere else, it's refused.

## DROP SUBSCRIPTION

```sql title="Remove a subscription"
DROP SUBSCRIPTION comments_on_101;
```

Its keys and their places go with it. If you create it again, it starts from now, or from its `FROM POSITION`.

## RESUME KEY

Tries a parked key again right away, from the event it stopped at:

```sql title="Try again, or skip the event first"
RESUME KEY fix_checks '["acme/app", 102]';

SKIP EVENT fix_checks '["acme/app", 102]' AT 1849302;
```

It's an error if the key isn't parked.

## SKIP EVENT

Takes one waiting event out of a key's queue, by its position. If the key was parked, it goes on. You can't skip an event while the key is leased.

`positions` in [`system.error`](../system-objects.md#systemerror) has the events a key stopped at.
