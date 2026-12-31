---
title: SQL overview
description: Every statement, and the types, operators and functions they share.
---

Switchboard has its own small SQL, which looks like Postgres. If something isn't on these pages, it probably isn't supported, and the error usually says what to write instead. The [spec](../../spec.md#grammar) has the full grammar.

## Statements

| statement | |
| --- | --- |
| [`CREATE`, `ALTER`, `DROP EVENT`](events.md) | define event types |
| [`INSERT`](insert.md) | add events |
| [`SELECT`](select.md) | read events, projections and system views |
| [`ATTACH`, `ALTER`, `DETACH MCP SERVER`](mcp-servers.md) | listen to an MCP server |
| [`CREATE`, `ALTER`, `DROP SUBSCRIPTION`](subscriptions.md) | send events to a target |
| [`RESUME KEY`, `SKIP EVENT`](subscriptions.md#resume-key) | recover a parked key |
| [`CREATE`, `DROP TARGET TYPE`](targets.md#create-target-type) | define the options of a kind of target |
| [`CREATE`, `ALTER`, `DROP TARGET`](targets.md#create-target) | name a place to deliver to |
| [`CREATE`, `ALTER`, `DROP PROJECTION`](projections.md) | keep a query's result up to date |
| [`CREATE AGGREGATE`](projections.md#create-aggregate) | define a fold of your own |
| [`SHOW`](../system-objects.md#views) | list what exists |

You can send several at once, separated by `;`. Each sees what the ones before it did, and if one fails, none of them take effect. So a [call](../run-statement.md#input) is a transaction, and there's no `BEGIN` or `COMMIT`.

There's no `UPDATE` or `DELETE`, because the log is append-only:

```sql error title="Not supported"
DELETE FROM agent.example.note_taken WHERE _position = 2;
```

## Names

Keywords can be in either case, and unquoted names become lower case.

| name of | looks like |
| --- | --- |
| an event | at least two parts, joined by dots: `agent.triage.pr_triaged` |
| anything else | one part, with no dot: `fix_checks` |
| a system column | starts with `_`. You can't declare a column like that |
| the server's own events and views | starts with `system.`. Only the server writes there |

## Types

| type | write it as |
| --- | --- |
| `TEXT` | `'on call'`, with `''` for a quote |
| `INT`, `BIGINT` | `42` |
| `DOUBLE PRECISION` | `1.5` |
| `BOOLEAN` | `TRUE`, `FALSE` |
| `TIMESTAMPTZ` | `'2026-01-31T09:30:00Z'`. Kept to the microsecond, and shown in UTC as `2026-01-31 09:30:00+00` |
| `INTERVAL` | `'5 minutes'`, `'1 day 02:00:00'`. Whole seconds, shown as `00:05:00`. 24 hours are `1 day` |
| `JSONB` | `'{"status": "open"}'`. Its numbers are 64-bit integers or doubles |
| `TEXT[]`, `INT[]`, `BIGINT[]`, `DOUBLE PRECISION[]`, `BOOLEAN[]` | `ARRAY['a', 'b']` |

A string takes the type of what it's compared with or inserted into. A smaller number type becomes a larger one by itself, and anything else needs a cast.

A time or an interval is written the same way in a result, an event's `data` and a cast to text, and you can use that text to write it again. Not every browser reads that text as a date, so in JavaScript write `new Date(at.replace(" ", "T") + ":00")`.

## Operators

| | |
| --- | --- |
| compare | `=` `<>` `<` `<=` `>` `>=`, `IS NULL`, `IS NOT NULL`, `IN (…)`, `BETWEEN 1 AND 5` |
| match text | `title LIKE 'fix%'`, or `ILIKE` to ignore case |
| combine | `AND` `OR` `NOT` |
| join text | `repo \|\| '#' \|\| number`. Numbers, booleans, times and intervals are written out |
| calculate | `+` `-` `*` `/` `%` |
| look in an array | `'urgent' = ANY(labels)` |
| look in JSON | `data -> 'user'` gives JSON, and `data ->> 'user'` gives text. A number picks from an array |
| cast | `CAST(x AS INT)`, `x::INT` |
| choose | `CASE WHEN … THEN … ELSE … END` |

Comparing anything with NULL gives NULL, and `WHERE` leaves those rows out. Text is compared by its bytes, so `'B'` comes before `'a'`.

`IN`, `BETWEEN`, `LIKE` and `ILIKE` can have `NOT` before them. In a pattern, `%` is any text and `_` is any one character. Put a backslash before either to match it as it is: `'100\%'`.

## Functions

| function | gives |
| --- | --- |
| `coalesce(a, b, …)` | the first that isn't NULL |
| `nullif(a, b)` | `a`, or NULL if it equals `b` |
| `greatest(a, b, …)`, `least(a, b, …)` | the largest or smallest that isn't NULL |
| `lower(text)`, `upper(text)` | the text in one case |
| `length(text)` | how many characters it has |
| `trim(text)` | the text without the spaces at its ends |
| `substring(text, start, length)` | part of it. The first character is 1, and without a length it goes to the end |
| `round(x)` | the nearest whole number, as a `DOUBLE PRECISION`. A half goes to the even side |
| `to_jsonb(x)` | `x` as JSON |
| `jsonb_set(json, '{path}', value)` | the JSON with one value replaced |
| `count`, `sum`, `min`, `max`, `latest_by_position`, `collect_list`, `collect_set` | see [Aggregates](select.md#aggregates) |

There's no `now()` and there are no random numbers, so a query gives the same result every time it reads the same events.
