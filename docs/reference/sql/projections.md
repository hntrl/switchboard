---
title: Projections
description: CREATE, ALTER and DROP PROJECTION, and CREATE AGGREGATE.
---

A projection keeps the result of a query up to date as events arrive. [The guide](../../guide/projections.md) shows what they're good for.

## CREATE PROJECTION

```sql title="Create a projection"
CREATE EVENT code.pr.opened VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL);
CREATE EVENT code.pr.merged VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL);

CREATE PROJECTION prs AS
  SELECT repo, number, latest_by_position(_event) AS last_event
  FROM code.pr.opened, code.pr.merged
  GROUP BY repo, number;
```

It starts from the beginning of the log. The query is a [`SELECT`](select.md) with some limits:

- no `DISTINCT`, `HAVING`, `ORDER BY`, `LIMIT` or `OFFSET`. Write those where you read it
- no system views
- no output whose name starts with `_`
- `GROUP BY` works on events, not on another projection. To combine projections, use a `JOIN`

Its name has no dot. Read it like a table:

```sql title="Read it"
SELECT * FROM prs WHERE repo = 'acme/app' ORDER BY number DESC LIMIT 20;
```

Each row also has `_sources`, the positions of the events it was made from. For the events themselves:

```sql title="The events behind a row"
SELECT * FROM log WHERE _position IN (3, 5);
```

## ALTER PROJECTION

```sql title="Change the query"
ALTER PROJECTION prs AS
  SELECT repo, number, latest_by_position(_event) AS last_event, count(*) AS events
  FROM code.pr.opened, code.pr.merged
  GROUP BY repo, number;
```

The new result is built from the start of the log. [Until it has caught up](#while-one-is-rebuilding), it can't be read.

When something a projection reads changes in a way that could change its rows, it's rebuilt too. That includes another projection.

## While one is rebuilding

After `CREATE` or `ALTER`, a projection's `status` is `rebuilding` until it has read the log up to that statement. For a long log that can take a while. In the meantime:

| | |
| --- | --- |
| `SELECT` | an error that names the projection and says how far it is |
| [`WITH (MIN_POSITION = n)`](select.md#with-min_position--n) | waits for it, up to 30 seconds |
| [`AS OF POSITION n`](select.md#as-of-position) | works, because it reads the log and not the rows kept |
| [a live read](../../workers/typescript-sdk.md#live) | gets nothing new, and then the new rows |

`system.projections` has its `position` and `lag`.

It's built from what's committed, so the call that defines or rebuilds a projection can't read it, even with `MIN_POSITION`. Read it in the next call.

## DROP PROJECTION

```sql title="Remove a projection"
DROP PROJECTION prs;
```

Removes it with its rows. It can't be dropped while another projection uses it.

## CREATE AGGREGATE

Defines a fold for what the [built-in aggregates](select.md#aggregates) can't do:

```sql title="The status of a pull request"
CREATE AGGREGATE pr_status(e code.pr.*) (
  STATE = TEXT,
  INIT = 'none',
  STEP = $$ CASE e._event
              WHEN 'code.pr.opened' THEN 'open'
              WHEN 'code.pr.merged' THEN 'merged'
              ELSE state END $$
);

SELECT repo, number, pr_status(*) AS status FROM code.pr.* GROUP BY repo, number;
```

| part | |
| --- | --- |
| `name(e source)` | the events it folds, and an alias for them |
| `STATE` | the type of the state |
| `INIT` | the state before the first event |
| `STEP` | an expression for the next state, in a string. It can use `state` and the event's columns |

Call it with `(*)`. It gets each group's events in the order of the log, and gives the last state.

An aggregate can't be altered or dropped, so give a changed one a new name.

## When one stops

If the query fails on an event, or the event [can't be upcast](events.md#events-that-cant-be-upcast), the projection stops there. `system.projections` has `status` and `error`, and [`system.error`](../system-objects.md#systemerror) has its position. You can still read its rows up to that event, unless it stopped while it was rebuilding. `ALTER` it to a query that handles the event. There's no way to skip one.

Projections that read a stopped one stop at the same position. Their `error` names it, such as ``it reads `prs`, which stopped at the event 12``. Altering that one rebuilds them too. The projections that a stopped one reads aren't affected. `system.error` has only the one that failed.
