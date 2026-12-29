---
title: Python SDK
description: The client and the serve loop of switchboard-sdk.
---

`switchboard-sdk` is for [writing workers](custom.md), and it can run statements too. It needs Python 3.11 or newer. It isn't on PyPI yet, so use it from the repo's uv workspace, in `sdks/python`.

Everything is `async`, and all times are in seconds.

## Switchboard

```py
from switchboard_sdk import Switchboard

async with Switchboard("http://127.0.0.1:7922", worker="mailer-1") as layer:
    rows = await layer.select("SHOW EVENTS")
```

The URL is `http://127.0.0.1:7922` by default. `worker` is the name in `leased_by` of `system.keys` and in `_appended_by`. Each process needs its own, so leave it out to get one that's unique. Without `async with`, call `close()` when you're done.

| method | |
| --- | --- |
| `run_statement(sql)` | runs one or more statements, and returns a result for each |
| `select(sql)` | runs one query, and returns its rows. It gets at most 1000, and doesn't say when there were more |
| `mcp(token=lease.token)` | an MCP server configuration (`type`, `url`, `headers`) for the run this lease starts. Not `async` |
| `take(subscription, lease=…, limit=1, wait=0)` | leases up to `limit` keys, waiting up to `wait` for one |
| `ack(lease)` | moves the key past the lease's events. The token goes on working |
| `extend(lease, duration)` | keeps the key for `duration` from now, or the token after an ack |
| `release(lease, error=None)` | gives the key back. With an `error`, that was a failed attempt. After an ack, it ends the token |

`serve` calls the last four for you.

## serve

```py
await serve(layer, deliver, type="webhook")
```

It delivers every subscription to targets of that type until it's cancelled. Then it gives back the keys it hasn't acked, and waits for the deliveries it has. It picks up new, changed and dropped subscriptions as it goes.

| argument | |
| --- | --- |
| `type` | the target type to serve. Required |
| `targets` | serve only the targets with these names |
| `concurrency` | deliveries at once for each subscription, 10 by default |
| `lease` | how long to lease a key for at a time, 60 by default. It's extended while `deliver` runs |

## deliver

```py
async def deliver(subscription: Subscription, lease: Delivery) -> None: ...
```

Call `await lease.ack()` once the events are accepted, and return when the run is over. Raising or returning without an ack is a failed attempt. `deliver` is cancelled when the lease is lost or the worker is stopping, but not after the ack, so don't block the event loop: run blocking work with `asyncio.to_thread`, and keep in mind that cancelling doesn't stop the thread.

| `subscription` | |
| --- | --- |
| `name` | the subscription |
| `target` | the target's `name`, `type` and `options` |

| `lease` | |
| --- | --- |
| `ack()` | says that the events are accepted |
| `key` | the key, as text |
| `options` | what the subscription's `WITH` comes to for these events, and defaults for the rest |
| `origin` | the subscription the key belongs to. It's another one after `DELIVER TO CURRENT` |
| `events` | what the subscription's query selects, oldest first |
| `positions` | where each event is in the log |
| `attempt` | 1 on the first try |
| `id`, `token`, `leased_until` | the lease itself, the token for `mcp`, and when it ends unless it's extended |

## Threads

`thread_id(lease)` is the UUID of the thread to deliver to, for a target type with the option `thread_id TEXT`. [The rules](overview.md#threads) are the ones our own workers have.

## Deep agents

`switchboard_sdk.deepagents` has a middleware that records when a deep agent starts and finishes. It needs the `deepagents` extra. [Live agent cards](../guide/live-agent-cards.md) shows how to use it.

## Errors

| exception | when |
| --- | --- |
| `StatementFailed` | a statement failed. The ones before it took effect |
| `Refused` | the server refused a worker call |
| `LeaseEnded` | the lease is over, so another worker may have the key. It's a kind of `Refused` |

When the server can't be reached, you get an `httpx.HTTPError`. `serve` handles that itself and tries again.
