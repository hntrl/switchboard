---
title: run_statement
description: The MCP tool that runs every Switchboard statement, what it returns, and the headers it reads.
---

`run_statement` is the only tool the server offers. It takes SQL text, runs it, and returns one result per statement. It's served over MCP's streamable HTTP transport at `/mcp`.

## Input

| argument | type | |
| --- | --- | --- |
| `sql` | string | one or more statements, separated by `;` |

Nothing runs unless all of the text parses. After that they run in order, and each sees what the ones before it did. The call takes effect as a whole: if one statement fails, none of them happened. A call that only reads sees the log at one position throughout.

Three things need a call of their own:

- reading a projection once it has the events you just inserted, with [`MIN_POSITION`](sql/select.md#with-min_position--n). A call that inserts reads projections as they were before it
- reading a projection that an earlier statement in the call [defines or rebuilds](sql/projections.md#while-one-is-rebuilding)
- `ATTACH` or `REFRESH` of an MCP server that an earlier statement in the call changes

## Headers

| header | what it does |
| --- | --- |
| `Switchboard-Caller` | the name recorded in `_appended_by`. It's `anonymous` without one. It's a name, not a credential |
| `Switchboard-Token` | a lease's token, which a worker mounts for the run it starts. Inserts then name the delivered events in `_in_response_to`, `_appended_by` is the run's target, and `DELIVER TO CURRENT` works. Once the run has ended, the call is refused |

The server answers only when the request's `Host` is loopback or one it was started with (`--allow-host`).

## Results

The tool's structured content is `{"results": […]}`, with one object per statement:

| statement | result |
| --- | --- |
| `SELECT`, `SHOW` | `rows`, and `truncated`, which is `true` when there were more than 1000 |
| `INSERT` | `inserted`: the `_id` and `_position` of each row, and whether it was a `duplicate` |
| `CREATE`, `ALTER` and `DROP EVENT` | `event`, `version` and `_position` |
| `ATTACH`, `ALTER` and `DETACH MCP SERVER` | `mcp_server`, `events` and `_position` |
| the same for a target, target type, subscription, projection or aggregate | its kind and name, such as `"subscription": "fix_checks"`, and `_position` |
| `RESUME KEY`, `SKIP EVENT` | `subscription`, `key`, and `next`, the position the key goes on from |

For example, this call has two statements:

```sql title="Two statements"
CREATE EVENT agent.example.note_taken VERSION 1 (topic TEXT NOT NULL, body TEXT);

INSERT INTO agent.example.note_taken (_id, topic, body)
VALUES ('note-1', 'standup', 'The release is on Thursday.');
```

```json title="Structured content"
{
  "results": [
    { "event": "agent.example.note_taken", "version": 1, "_position": 1 },
    { "inserted": [{ "_id": "note-1", "_position": 2, "duplicate": false }] }
  ]
}
```

## Errors

A failed call has `isError` set, and its text says what went wrong and often what to write instead. The dialect isn't all of Postgres. For example, the log is append-only, so there's no `UPDATE`:

```sql error title="Not supported"
UPDATE agent.example.note_taken SET body = 'Friday.';
```

```text title="Error"
1:1: `UPDATE` isn't supported: the log is append-only
hint: insert an event that records the change
```

When the call had several statements, the error ends with a line such as `statement 2 failed, so nothing in this call took effect`. Fix that one and send them all again.

## Instructions

The server sends its SQL guide as the MCP server instructions. It's the same text as [the `switchboard` skill](../../skills/switchboard/SKILL.md), so a client that uses instructions doesn't need the skill installed.
