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
  DELIVER TO ci_fixer
  WITH (prompt = 'Fix the failed checks and push.')
  FROM POSITION 0;

INSERT INTO ci.check.failed (repo, number, name) VALUES ('acme/app', 101, 'unit tests');
```

The query is `SELECT … FROM … [WHERE …]`, over events only. It can't read projections or views, join or group. The clauses after it can be in any order:

| clause | | default |
| --- | --- | --- |
| `DELIVER TO name` | the target, or [`CURRENT`](#deliver-to-current) | required |
| `PARTITION BY a, b` | the key. Events with the same values are delivered in order, one delivery at a time | one key for everything |
| `COALESCE AFTER d` | wait until a key has been quiet for `d`, then deliver up to 1000 events at once | each event by itself |
| `MAX ATTEMPTS n` | failed deliveries before the key parks | 5 |
| `WITH (name = value)` | the target type's subscription options | the type's defaults |
| `FROM POSITION n` | where to start. `0` is the whole log | from now on |

A duration is a whole number of `SECONDS`, `MINUTES`, `HOURS` or `DAYS`.

### Keys as text

`system.keys`, `RESUME KEY` and workers use a key's text:

| `PARTITION BY` | key |
| --- | --- |
| one column | its value: `acme/app` |
| several | a JSON array: `["acme/app", 101]` |
| none, or NULL | the empty string |

A key over 512 bytes is cut to its first 100 characters and a hash.

If the `WHERE` or `PARTITION BY` fails on an event, such as a cast of text that isn't a number, every key waits there. `system.subscriptions` has the `error`, and an `ALTER` that fixes the query gets it going.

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

Inside a run that a worker started with a lease token, `CURRENT` is that run's own target and key:

```sql title="From inside the run for pull request 101"
CREATE EVENT review.comment.posted VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL, body TEXT);

CREATE SUBSCRIPTION comments_on_101 AS
  SELECT * FROM review.comment.posted WHERE repo = 'acme/app' AND number = 101
  DELIVER TO CURRENT;
```

It takes no `PARTITION BY`. It has the `WITH` options of the subscription that started the run, except for the ones you set. Anywhere else, it's refused.

## DROP SUBSCRIPTION

```sql title="Remove a subscription"
DROP SUBSCRIPTION comments_on_101;
```

Its keys and their places go with it. If you create it again, it starts from now, or from its `FROM POSITION`.

## RESUME KEY

Tries a parked key again, from the event it stopped at:

```sql title="Try again, or skip the event first"
RESUME KEY fix_checks '["acme/app", 102]';

SKIP EVENT fix_checks '["acme/app", 102]' AT 1849302;
```

It's an error if the key isn't parked.

## SKIP EVENT

Takes one waiting event out of a key's queue, by its position. If the key was parked, it goes on. You can't skip an event while the key is leased.

`system.key.parked` has the positions of the events a key stopped at.
