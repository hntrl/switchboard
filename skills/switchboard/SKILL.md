---
name: switchboard
description: "How to write Switchboard's SQL dialect: events, inserts, selects, MCP servers, subscriptions, targets, projections."
---

# Writing Switchboard SQL

This is a stub that grows with the dialect. Statements in docs/spec.md land milestone by milestone.

## Write this / Not

| Write this | Not | Why |
| --- | --- | --- |
| `PARTITION BY call_id` | `KEY BY call_id` | `PARTITION BY` is the subscription's key |
| `COALESCE AFTER 5 SECONDS` as a clause | `COALESCE AFTER` inside `WITH (…)` | `WITH (…)` holds only the target type's `SUBSCRIPTION OPTIONS` |
| `DELIVER TO CURRENT` inside a leased run | a hard-coded thread or session id | the layer resolves the run's lease token to its own target and key |
| `INSERT INTO agent.<id>.<thing> …` for a result | waiting on a `delivery.completed` event | there's no result event. The agent writes what matters as its own events |
| `CREATE EVENT` before inserting | inserting into an undefined event | nothing is inferred from a first insert |
| `UNIQUE (…)` on the event definition | read, then insert if missing | when two writers race, the second insert fails and names the existing event |
| `RESUME KEY` / `SKIP EVENT` | `UPDATE system.keys …` | the log is append-only, and `system.keys` is a read-only view |
| `FROM x@1` to pin a version | assuming `FROM x` returns events as written | `FROM x` reads the latest version and upcasts older events |

## Example

```sql
CREATE EVENT agent.example.note_taken VERSION 1 (
  topic TEXT NOT NULL,
  body TEXT
) DESCRIPTION 'An agent took a note.';

INSERT INTO agent.example.note_taken (topic, body)
VALUES ('standup', 'The drift ratchet is in.');

SELECT _position, topic, body
FROM agent.example.note_taken
ORDER BY _position;
```

The full language is in docs/spec.md.
