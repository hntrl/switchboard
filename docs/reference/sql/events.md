---
title: Events
description: CREATE EVENT, ALTER EVENT and DROP EVENT.
---

An event type says what columns an event has. It has to exist before anything is inserted. For when to use what, see [the guide](../../guide/events.md).

## CREATE EVENT

```sql title="Create an event type"
CREATE EVENT code.pr.opened VERSION 1 (
  repo TEXT NOT NULL,
  number INT NOT NULL CHECK (number > 0),
  author TEXT,
  UNIQUE (repo, number)
) DESCRIPTION 'A pull request was opened.';
```

| part | |
| --- | --- |
| `VERSION n` | the first version, normally 1. Required |
| `column type` | any of the [types](overview.md#types) |
| `NOT NULL` | an insert has to set the column |
| `CHECK (expr)` | an insert is refused when this is false. NULL passes |
| `UNIQUE (a, b)` | no two events have the same values |
| `DESCRIPTION '…'` | shown in `SHOW EVENTS` and to MCP clients |

`UNIQUE` covers events of every version. An event with a NULL in one of the columns never collides, and `JSONB` and array columns can't be used.

There's no `IF NOT EXISTS`. Creating a type that already exists is an error.

## ALTER EVENT

Adds the next version. State all of its columns, not only the new ones:

```sql title="Add a version"
ALTER EVENT code.pr.opened ADD VERSION 2 (
  repo TEXT NOT NULL,
  number INT NOT NULL CHECK (number > 0),
  author TEXT,
  draft BOOLEAN NOT NULL,
  UNIQUE (repo, number)
) UPCAST FROM 1 AS SELECT *, FALSE AS draft;
```

Without an `UPCAST`, a version can only add columns that can be NULL. Any other change is refused.

An `UPCAST` turns an event of the version just before into this one:

- `*` stands for the old version's columns, and a named item replaces one of them.
- A column that isn't in it is NULL.
- A `UNIQUE` can't use a column that an `UPCAST` computes.

Stored events don't change. See [which version a `SELECT` reads](select.md#from).

### Events that can't be upcast

An `ALTER` doesn't try the `UPCAST` on the events already stored. If it fails on one, or leaves a `NOT NULL` column NULL, reading that event at the new version is an error that says which event it is:

```text
`code.pr.opened` version 1 can't be upcast to version 2 at the event 20: invalid input syntax for type integer: "seven"
```

Reads that leave the event out still work. So do reads that don't use the column, and `FROM code.pr.opened@1`. A subscription [skips the event](subscriptions.md#events-the-query-fails-on), and a projection [stops there](projections.md#when-one-stops).

An `ALTER` is also refused if it would break a subscription, projection or aggregate that reads the type. Types that come from an attached server are changed with [`ALTER MCP SERVER`](mcp-servers.md#alter-mcp-server).

## DROP EVENT

```sql title="Remove a type"
DROP EVENT code.pr.opened;
```

The type's events stay in `log`. It can't be dropped while something reads it.

If you create the name again, start at the version after the last one. The new type doesn't read the old one's events.
