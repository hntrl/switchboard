---
title: TypeScript SDK
description: The client and the serve loop of @switchboard/sdk.
---

`@switchboard/sdk` is for [writing workers](custom.md), and it can run statements too. It isn't on npm yet, so use it from the repo's pnpm workspace, in `sdks/ts`. Its source uses only web-standard APIs.

All times are in seconds.

## Switchboard

```ts
import { Switchboard } from "@switchboard/sdk";

const layer = new Switchboard("http://127.0.0.1:7922", { worker: "mailer-1" });
```

The URL is `http://127.0.0.1:7922` by default. `worker` is the name in `leased_by` of `system.keys` and in `_appended_by`. Each process needs its own, so it's random if you leave it out.

| method | |
| --- | --- |
| `runStatement(sql)` | runs one or more statements, and returns a result for each |
| `select(sql)` | runs one query, and returns its rows. It gets at most 1000, and doesn't say when there were more |
| `mcp(lease)` | an MCP server configuration (`type`, `url`, `headers`) for the run this lease starts |
| `take(subscription, { lease, limit, wait })` | leases up to `limit` keys (1 by default), waiting up to `wait` for one |
| `ack(lease)` | moves the key past the lease's events |
| `extend(lease, duration)` | keeps the key for `duration` from now |
| `release(lease, error?)` | gives the key back. With an `error`, that was a failed attempt |

`serve` calls the last four for you.

## serve

```ts
await serve(layer, deliver, { type: "webhook", signal });
```

It delivers every subscription to targets of that type until `signal` aborts, then gives back the keys it holds. It picks up new, changed and dropped subscriptions as it goes.

| option | |
| --- | --- |
| `type` | the target type to serve. Required |
| `signal` | an `AbortSignal` that ends it. Required |
| `targets` | serve only the targets with these names |
| `concurrency` | keys at once for each subscription, 10 by default |
| `lease` | how long to lease a key for at a time, 60 by default. It's extended while `deliver` runs |

## deliver

```ts
type Deliver = (subscription: Subscription, lease: Lease, signal: AbortSignal) => Promise<void>;
```

Resolve when the work is done, and reject when it failed. `signal` aborts when the lease is lost or the worker is stopping.

| `subscription` | |
| --- | --- |
| `name` | the subscription |
| `origin` | the subscription its keys belong to. The same as `name`, except after `DELIVER TO CURRENT` |
| `options` | what its `WITH` set, and defaults for the rest |
| `target` | the target's `name`, `type` and `options` |

| `lease` | |
| --- | --- |
| `key` | the key, as text |
| `events` | what the subscription's query selects, oldest first |
| `positions` | where each event is in the log |
| `attempt` | 1 on the first try |
| `id`, `token`, `leasedUntil` | the lease itself, the token for `mcp`, and when it ends unless it's extended |

## Errors

| error | when |
| --- | --- |
| `StatementFailed` | a statement failed. The ones before it took effect |
| `Refused` | the server refused a worker call |
| `LeaseEnded` | the lease is over, so another worker may have the key. It's a kind of `Refused` |

When the server can't be reached, you get the error from `fetch`. `serve` handles that itself and tries again.
