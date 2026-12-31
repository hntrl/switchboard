---
title: MCP servers
description: Attach a server that offers MCP Events, so what happens there lands in the log.
---

Some MCP servers can tell you when something happens. They support MCP Events ([SEP-3415](../spec.md#attaching-mcp-events-servers)), a proposed extension of the protocol. Attach one, and Switchboard creates its event types and listens to them. There's no webhook handler to write.

A server that only offers tools can't be attached. For a source like that, have a script or an agent `INSERT` the events.

## Attach one

```sql title="Every event type it offers"
ATTACH MCP SERVER github URL 'https://mcp.github.com';
```

```sql title="Only some, with the server's own filters"
ATTACH MCP SERVER pagerduty URL 'https://mcp.pagerduty.com'
  LISTEN incident.triggered (priority = 'P1'),
         incident.resolved;
```

> These URLs are examples. Check that your server offers MCP Events before you attach it.

Each type becomes an event named after the server, such as `pagerduty.incident.triggered`, with columns from the schema the server publishes. You can read it and subscribe to it like any other. If a field has no column, it's still in `data` when you read from `log`.

Listening starts from now. What happened before you attached the server isn't fetched.

## Check that it's listening

```sql title="One row per listener"
SELECT event, status, last_append, error, last_gap
FROM system.mcp_servers
WHERE server = 'pagerduty';
```

| `status` | what it means |
| --- | --- |
| `starting` | it hasn't connected yet |
| `listening` | events are added as they arrive |
| `retrying` | the server can't be reached. It keeps trying, up to a minute apart |
| `stopped` | the server refused. `error` says why |

A listener remembers where it was, so a restart or an outage doesn't lose or repeat events. If the server itself says it skipped some, `last_gap` has the time.

An event that can't be stored, such as one that doesn't match the server's own schema, is skipped, and listening goes on. Each one is recorded, with the message the server sent:

```sql title="What was skipped, and why?"
SELECT event, event_id, code, error, payload
FROM system.error
WHERE name = 'pagerduty' AND outcome = 'event_skipped';
```

The server's other failures are there too: when it starts `retrying`, is `stopped`, or says that it skipped events. You can [subscribe](subscriptions.md) to them, to hear about them.

A `stopped` listener tries again when you `REFRESH` the server or restart Switchboard.

## Give it a token

If the server needs a token, set it when you attach:

```sql title="Attach with a token"
ATTACH MCP SERVER pagerduty_eu URL 'https://mcp.pagerduty.com'
  TOKEN 'your-token';
```

```sql title="Change the token"
ALTER MCP SERVER pagerduty_eu TOKEN 'your-new-token';
```

It's sent as a bearer token, and only to that server. Changing it reconnects the listeners where they were, including ones that had `stopped`. Detaching the server deletes it.

Nothing you can query shows the token: the log only says that there is one. It's stored as plain text in Switchboard's Postgres, so protect the data folder and its backups. If an agent runs the statement, the token is in the agent's transcript, so run it yourself.

If the server delivers by webhook, Switchboard also needs a public `https` address. See [Running the server](running-the-server.md#receive-webhooks).

## Keep it up to date

When the server adds event types or changes their fields, read its list again:

```sql title="Pick up new types and columns"
ALTER MCP SERVER pagerduty REFRESH;
```

Or have Switchboard do it. It's off unless you ask for it, in `ATTACH` or later:

```sql title="Pick them up as they appear"
ALTER MCP SERVER pagerduty AUTO REFRESH ON;
```

Switchboard then reads the list again when the server says that it changed, and every 10 minutes in case it doesn't. A refresh that can't be made, such as one that drops a column a subscription reads, changes nothing. `refresh_error` in `system.mcp_servers` says why, and so does a [`system.error`](../reference/system-objects.md#systemerror).

The server owns these definitions, so `ALTER EVENT` doesn't work on them. To listen to something else, detach the server, and attach it again in the next call:

```sql title="Stop listening"
DETACH MCP SERVER pagerduty;
```

The events it already added stay in the log.

## Watch Switchboard from another client

It works the other way too. Switchboard is an MCP Events server itself, so a client that supports them can list its event types, poll them or stream them [from `/mcp`](../reference/mcp-events.md). They can filter with a condition in the dialect. That's read-only, and there are no retries. For work that has to get done, use a [subscription](subscriptions.md).
