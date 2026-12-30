---
title: SELECT
description: Read events, projections and system views.
---

```sql title="The latest failures"
CREATE EVENT code.check.failed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
);
CREATE EVENT code.check.passed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
);

INSERT INTO code.check.failed (repo, number, name)
VALUES ('acme/app', 101, 'lint'),
       ('acme/app', 101, 'unit tests'),
       ('acme/docs', 7, 'links');

INSERT INTO code.check.passed (repo, number, name) VALUES ('acme/app', 101, 'lint');

SELECT number, name, _recorded_at
FROM code.check.failed
WHERE repo = 'acme/app'
ORDER BY _position DESC
LIMIT 10;
```

The clauses go in this order. Only `SELECT` and `FROM` are required:

```text title="Order of clauses"
SELECT [DISTINCT] … FROM … [JOIN … ON …]
  [AS OF POSITION n] [WITH (MIN_POSITION = n)]
  [WINDOW SESSION (…)] [WHERE …] [GROUP BY …] [HAVING …]
  [ORDER BY …] [LIMIT n] [OFFSET n]
```

An output that isn't a plain column needs a name, such as `count(*) AS failures`. There are no subqueries, and no `WITH` or `UNION`.

`DISTINCT` returns each row once. With it, `ORDER BY` can only use what's selected, and you can't select `JSONB` or arrays.

## FROM

| source | reads |
| --- | --- |
| `code.check.failed` | one event type. Older events are read as the latest version |
| `code.check.failed@1` | only events written at version 1 or earlier, as version 1 |
| `code.check.failed, code.check.passed` | both types together, not joined. For that, use [`JOIN`](#join) |
| `code.*` | every type whose name starts with `code.` |
| `log` | every event, including those of dropped types |
| `prs` | a [projection](projections.md) |
| `system.keys` | a [system view](../system-objects.md#views) |

When there's more than one type, you get the columns that all of them have with the same type, and `data`. From `log`, you get the system columns and `data`. `data` is the event as it was written, as JSON:

```sql title="Read a column from the log"
SELECT _event, data ->> 'name' AS check_name
FROM log
WHERE _event IN ('code.check.failed', 'code.check.passed');
```

## Order and limits

Rows come in the order of `_position`, unless `ORDER BY` says otherwise. Ties are ordered by `_position` too. NULLs come last, or first with `DESC`, and `NULLS FIRST` or `NULLS LAST` changes that.

You get at most 1000 rows. If there were more, `truncated` is `true`. For the next page, use the last position you saw:

```sql title="The next page"
SELECT * FROM code.* WHERE _position > 4 LIMIT 100;
```

`OFFSET n` skips rows instead. It's slower the further you go.

## AS OF POSITION

Reads as if the log ended at that position:

```sql title="Before the check passed"
SELECT _event, name FROM code.* AS OF POSITION 5;
```

A position the log hasn't got to is an error. A projection is worked out again from the log, by its current definition, so this is slower than reading it as it is now.

## WITH (MIN_POSITION = n)

Waits until the projections in the query have read the log up to `n`, and aren't [rebuilding](projections.md#while-one-is-rebuilding). Use it to see something you just inserted. After 30 seconds, or if a projection has stopped, it's an error.

Send it in the call after the insert. A call that writes reads projections as they were before it, so there a position that the log hadn't got to is an error at once.

## JOIN

A query can have one join, inner or `LEFT`:

```sql title="Failures of checks that have also passed"
SELECT f.repo, f.name, p._position AS passed_at
FROM code.check.failed f
JOIN code.check.passed p ON p.repo = f.repo AND p.name = f.name;
```

`ON` takes only `=` between the two sides, joined by `AND`. Put other conditions in `WHERE`. You can't use `*` with a join, and system views can't be joined.

## Aggregates

With `GROUP BY` there's a row for each group. Without it there's one row, even when nothing matches.

```sql title="Failures by repo"
SELECT repo, count(*) AS failures, collect_set(name) AS checks
FROM code.check.failed
GROUP BY repo
ORDER BY failures DESC;
```

| aggregate | gives |
| --- | --- |
| `count(*)`, `count(x)` | how many rows, or how many where `x` isn't NULL |
| `sum(x)`, `min(x)`, `max(x)` | the sum, smallest and largest. Integers add up to a `BIGINT` |
| `latest_by_position(x)` | the last `x` that isn't NULL |
| `collect_list(x)` | an array of every `x` that isn't NULL, in order |
| `collect_set(x)` | the same without repeats, sorted |
| `name(*)` | your own [aggregate](projections.md#create-aggregate) |

They work in `SELECT`, `HAVING` and `ORDER BY`. You can't use `*` with `GROUP BY`, and system views can't be grouped.

Groups come in the order of their first event.

`WHERE` picks the events that are grouped, and `HAVING` picks from the groups:

```sql title="Repos with more than one failure"
SELECT repo, count(*) AS failures
FROM code.check.failed
WHERE name NOT LIKE 'lint%'
GROUP BY repo
HAVING count(*) > 1;
```

## WINDOW SESSION

Splits each group where nothing happened for longer than the time you give:

```sql title="Bursts of failures"
SELECT repo, WINDOWSTART AS started, count(*) AS failures
FROM code.check.failed
WINDOW SESSION (30 MINUTES)
GROUP BY repo;
```

It goes by `_occurred_at`, or by `_recorded_at` for events without one. `WINDOWSTART` is the time of the session's first event.
