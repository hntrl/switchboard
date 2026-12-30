---
title: Events
description: Define what can happen, record it once, and change the definition later.
---

An event is something that happened: a check failed, a pull request was triaged, a customer wrote back. Each one has a type, and a type has to be created before anything of that type is inserted.

## Define a type

```sql title="Create an event type"
CREATE EVENT agent.triage.pr_triaged VERSION 1 (
  repo TEXT NOT NULL,
  number INT NOT NULL,
  severity TEXT CHECK (severity IN ('low', 'high')),
  UNIQUE (repo, number)
) DESCRIPTION 'An agent triaged a pull request.';
```

A name has at least two parts, joined by dots. By convention, an agent's own types go under `agent.<id>`, so everyone can tell who writes them. `system.*` belongs to the server.

Name an event for what happened, not for what should happen next. Whoever subscribes decides that.

`SHOW EVENTS` lists every type with its definition. Agents can read it to find out what they can subscribe to, so a good `DESCRIPTION` helps them.

## Record it once

Agents and scripts retry, so an insert has to be safe to repeat. There are two ways to do that, for two different problems.

**The same writer tries again.** Set `_id` yourself. A second insert with the same `_id` from the same caller adds nothing, and returns the first event marked `duplicate`:

```sql title="Safe to retry"
INSERT INTO agent.triage.pr_triaged (_id, repo, number, severity)
VALUES ('triage-101', 'acme/app', 101, 'high');
```

**Two writers make the same decision.** Put `UNIQUE` on the type. When two agents triage the same pull request, the second insert fails:

```text title="Error"
UNIQUE (repo, number) on agent.triage.pr_triaged is already taken by the event at _position 2, _id 'triage-101'
hint: read it: SELECT * FROM agent.triage.pr_triaged WHERE _position = 2
```

The agent that lost can read the winner's verdict and move on. This works better than looking first and inserting if there's nothing, because another writer can get in between.

## Say when and why

Every event has a `_position` in the log, and `_recorded_at` says when it was added. If it happened earlier, set `_occurred_at`. If another event led to it, name that event with `IN RESPONSE TO`:

```sql title="When it happened, and what led to it"
CREATE EVENT agent.triage.owner_paged VERSION 1 (owner TEXT NOT NULL);

INSERT INTO agent.triage.owner_paged IN RESPONSE TO ('triage-101')
  (_occurred_at, owner)
VALUES ('2026-01-31T09:30:00Z', 'grace');
```

An agent that a Codex, Claude or Pi [worker](../workers/overview.md) started doesn't need `IN RESPONSE TO`. The events it was given are filled in.

## Read them

`FROM` takes one type, several, everything under a prefix, or the whole `log`:

```sql title="Everything the triage agent did"
SELECT _position, _event, data
FROM agent.triage.*
WHERE _position > 0
LIMIT 50;
```

When there's more than one type, you get the columns they share, plus `data` with each event's payload as JSON.

A `SELECT` returns at most 1000 rows, and sets `truncated` when there were more. For the next page, ask for `_position` greater than the last one you saw.

## Change a type

Write out the whole next version. A new column that can be NULL needs nothing else:

```sql title="Add a column"
ALTER EVENT agent.triage.pr_triaged ADD VERSION 2 (
  repo TEXT NOT NULL,
  number INT NOT NULL,
  severity TEXT CHECK (severity IN ('low', 'high')),
  reason TEXT,
  UNIQUE (repo, number)
);
```

For anything more, such as a new `NOT NULL` column, add an `UPCAST`. It says how to read the version before it:

```sql title="Fill in a new column for old events"
ALTER EVENT agent.triage.pr_triaged ADD VERSION 3 (
  repo TEXT NOT NULL,
  number INT NOT NULL,
  severity TEXT CHECK (severity IN ('low', 'high')),
  reason TEXT,
  automatic BOOLEAN NOT NULL,
  UNIQUE (repo, number)
) UPCAST FROM 2 AS SELECT *, TRUE AS automatic;
```

Stored events don't change. `FROM agent.triage.pr_triaged` reads all of them as version 3, and `FROM agent.triage.pr_triaged@1` returns only what was written as version 1, the way it was written.

The `UPCAST` runs when an event is read, not when you add it. If it fails on an old event, or leaves a `NOT NULL` column NULL, the read is an error with that event's version and position. After you add a version, count the column to check it:

```sql title="Check the new version on every event"
SELECT count(automatic) AS checked FROM agent.triage.pr_triaged;
```

`DROP EVENT` removes the type and keeps its events, which stay readable in `log`.

## Next

- [MCP servers](mcp-servers.md) can define events for you and add them as they happen.
- [Subscriptions](subscriptions.md) send events to an agent.
- The reference has every rule for [event types](../reference/sql/events.md), [`INSERT`](../reference/sql/insert.md) and [`SELECT`](../reference/sql/select.md).
