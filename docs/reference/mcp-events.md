---
title: MCP Events
description: Watch the log from any client that supports MCP Events.
---

Switchboard is an MCP Events server as well as a client of them. A client that supports the extension can watch any event type without SQL. It's served at `/mcp`, next to [the tool](run-statement.md), and announced as the `io.modelcontextprotocol/events` extension.

It only reads, and it doesn't keep track of who has seen what. For work that has to be done once per key, with retries, use a [subscription](sql/subscriptions.md).

> MCP Events is a proposed extension (SEP-3415), so it can still change.

## events/list

Lists every event type, including `system.*`:

```json title="One event type"
{
  "name": "code.pr.opened",
  "description": "A pull request was opened.",
  "delivery": ["poll", "push"],
  "inputSchema": {
    "type": "object",
    "properties": {
      "repo": { "type": "string" },
      "number": { "type": "integer" },
      "_where": {
        "type": "string",
        "description": "A condition over the columns, as after WHERE in the SQL dialect."
      }
    },
    "additionalProperties": false
  },
  "payloadSchema": {
    "type": "object",
    "properties": { "repo": { "type": "string" }, "number": { "type": "integer" } },
    "required": ["repo", "number"]
  }
}
```

`payloadSchema` has the type's columns, and `inputSchema` has the ones you can filter by. Delivery by webhook isn't offered.

## events/poll

Gets the events after a cursor. An `Mcp-Name` header has to repeat the event's name.

```sh title="Poll one repo's pull requests"
curl http://127.0.0.1:7922/mcp \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'Mcp-Name: code.pr.opened' \
  -d '{"jsonrpc": "2.0", "id": 1, "method": "events/poll",
       "params": {"name": "code.pr.opened", "cursor": "0", "arguments": {"repo": "acme/app"}}}'
```

| parameter | |
| --- | --- |
| `name` | the event type. Required |
| `arguments` | columns and the values they have to equal, and a [condition](#conditions) in `_where` |
| `cursor` | read what comes after this. Without one, you get no events, only a cursor for now |
| `maxEvents` | at most this many, up to 1000 |
| `maxAgeMs` | skip events that were added longer ago than this |

```json title="Result"
{
  "resultType": "complete",
  "events": [
    {
      "eventId": "20",
      "name": "code.pr.opened",
      "timestamp": "2026-01-31T09:30:00.350032Z",
      "data": { "repo": "acme/app", "number": 7 },
      "cursor": "20"
    }
  ],
  "cursor": "20",
  "truncated": false,
  "hasMore": false,
  "nextPollMs": 5000
}
```

- A cursor is a position in the log, and `"0"` is the start.
- `eventId` is the position too, because an `_id` is unique only for each writer.
- `timestamp` is `_occurred_at`, or `_recorded_at` without one.
- When `hasMore` is `true`, poll again right away. Otherwise, wait for `nextPollMs`.
- `truncated` is `true` when `maxAgeMs` skipped something.

### Conditions

For more than equality, put a condition in the `_where` argument. It's what you'd write after `WHERE` in a [SELECT](sql/select.md), and can use any column, including the ones that start with `_`:

```json title="Arguments: one repo's newer pull requests"
{ "repo": "acme/app", "_where": "number > 100 AND _writer = 'github'" }
```

An event has to match every argument. One that doesn't match is never sent.

## events/stream

Takes the same parameters as a poll, except `maxEvents`, and stays open. It answers with server-sent events, each a notification:

| notification | |
| --- | --- |
| `notifications/events/active` | the first one, with the `cursor` it starts from |
| `notifications/events/event` | an event, in the same form as in a poll |
| `notifications/events/heartbeat` | the current `cursor`, after 15 seconds with nothing new |
| `notifications/events/terminated` | the last one, with an `error`, when the event type was dropped or lost a column, or the condition failed on an event |

If the connection drops, open another one with the last `cursor` you got.

## Errors

| code | when |
| --- | --- |
| `-32602` | a parameter is wrong, such as an argument that isn't a column, or a condition that can't run |
| `-32020` | `Mcp-Name` is missing or doesn't match `name` |
| `-32023` | there's no such event type |
| `-32026` | the event type changed while you were streaming it. List the types again |
| `-32603` | something failed on the server, such as an event that [can't be upcast](sql/events.md#events-that-cant-be-upcast). To get past that one, use its position as the `cursor` |
