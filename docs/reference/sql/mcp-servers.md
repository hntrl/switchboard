---
title: MCP servers
description: ATTACH MCP SERVER, ALTER MCP SERVER and DETACH MCP SERVER.
---

These work with servers that support MCP Events. [The guide](../../guide/mcp-servers.md) covers tokens, webhooks and what to do when a listener stops.

## ATTACH MCP SERVER

```sql title="Attach a server"
ATTACH MCP SERVER pagerduty URL 'https://mcp.pagerduty.com'
  LISTEN incident.triggered (priority = 'P1'),
         incident.resolved;
```

| part | |
| --- | --- |
| the name | the first part of its events' names, such as `pagerduty.incident.triggered` |
| `URL '…'` | the server's MCP endpoint. It can't hold a password |
| `LISTEN …` | which of its event types to listen to, by the server's names. All of them if you leave it out |
| `(name = value)` | arguments the server takes for that type, such as a filter |
| `TOKEN '…'` | a [bearer token](../../guide/mcp-servers.md#give-it-a-token) to send the server. The log and the system views never show it |
| `AUTO REFRESH ON` | read its event types again [when they change](#alter-mcp-server). `OFF` if you leave it out |

Switchboard reads the server's list of event types and creates one for each that it listens to. Listening starts from now.

### Columns

They come from the server's `payloadSchema`, and can all be NULL:

| in the schema | column |
| --- | --- |
| a string, integer, number or boolean | `TEXT`, `BIGINT`, `DOUBLE PRECISION` or `BOOLEAN` |
| an array of those | an array |
| anything else | `JSONB` |

The server's id for an event becomes its `_id`, and the server's timestamp its `_occurred_at`. An event that arrives twice is added once.

## ALTER MCP SERVER

```sql title="Read its event types again"
ALTER MCP SERVER pagerduty REFRESH;
```

Adds new types, and a new version of each type whose schema changed. Listeners stay where they were, and one that had stopped tries again.

```sql title="Change its token"
ALTER MCP SERVER pagerduty TOKEN 'your-new-token';
```

Its listeners reconnect with the new token and carry on from where they were.

```sql title="Refresh it automatically"
ALTER MCP SERVER pagerduty AUTO REFRESH ON;
```

Switchboard refreshes the server when it says that its event types changed, and reads them every 10 minutes in case it doesn't. A refresh that changed something is recorded by the caller `mcp:<server>`, and one that couldn't be made is a [`system.error`](../system-objects.md#systemerror). Without `LISTEN`, new event types are added too. `AUTO REFRESH OFF` stops it.

To listen to something else, detach the server and attach it again, in two calls.

## DETACH MCP SERVER

```sql title="Stop listening"
DETACH MCP SERVER pagerduty;
```

Its events stay in `log`. Its token is deleted.

## SHOW MCP SERVERS

One row per listener, from [`system.mcp_servers`](../system-objects.md#systemmcp_servers).
