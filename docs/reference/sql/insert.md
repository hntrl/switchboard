---
title: INSERT
description: Add one or more events of a type to the log.
---

```sql title="Insert two events"
CREATE EVENT code.check.failed VERSION 1 (
  repo TEXT NOT NULL, name TEXT NOT NULL, labels TEXT[], details JSONB
);

INSERT INTO code.check.failed (_id, repo, name, labels, details)
VALUES ('run-7731', 'acme/app', 'unit tests', ARRAY['flaky'], '{"exit_code": 1}'),
       ('run-7732', 'acme/app', 'lint', NULL, NULL);
```

```json title="Result"
{
  "inserted": [
    { "_id": "run-7731", "_position": 2, "duplicate": false },
    { "_id": "run-7732", "_position": 3, "duplicate": false }
  ]
}
```

Name every column you give a value for. One you leave out is NULL. Values are literals, so expressions and `INSERT … SELECT` don't work.

An `INSERT` is all or nothing. If one row is refused, none are added. It always writes the type's latest version.

## Columns you can set

Besides the type's own columns:

| column | |
| --- | --- |
| `_id` | your own id for the event. It's generated if you leave it out |
| `_occurred_at` | when it happened, if that isn't now |

The server sets the [other system columns](../system-objects.md#system-columns).

## Repeats

If the same caller already inserted an event with that `_id`, nothing is added. You get the first one back with `duplicate` set to `true`, even if the other values are different. Two callers can use the same `_id` for different events.

A row that breaks a `UNIQUE` is an error instead, which names the event that has the values.

## IN RESPONSE TO

Names the events that led to this one, by `_id`:

```sql title="Say what it's in response to"
CREATE EVENT agent.ci_fixer.fix_pushed VERSION 1 (sha TEXT NOT NULL);

INSERT INTO agent.ci_fixer.fix_pushed IN RESPONSE TO ('run-7731') (sha)
VALUES ('c0ffee1');
```

The ids end up in `_in_response_to`. They aren't checked, so a wrong one isn't an error. In a run that a worker started with a lease token, the delivered events' ids are added after yours.
