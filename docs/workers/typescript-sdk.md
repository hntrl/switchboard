---
title: TypeScript SDK
description: The client, live reads and the serve loop of @switchboard/sdk.
---

`@switchboard/sdk` is for [writing workers](custom.md), and it can run statements and follow queries too. It isn't on npm yet, so use it from the repo's pnpm workspace, in `sdks/ts`. Its source uses only web-standard APIs.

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
| `live(sql, { signal })` | follows one query's rows, [see below](#live) |
| `mcp(lease)` | an MCP server configuration (`type`, `url`, `headers`) for the run this lease starts |
| `take(subscription, { lease, limit, wait })` | leases up to `limit` keys (1 by default), waiting up to `wait` for one |
| `ack(lease)` | moves the key past the lease's events. The token goes on working |
| `extend(lease, duration)` | keeps the key for `duration` from now, or the token after an ack |
| `release(lease, error?)` | gives the key back. With an `error`, that was a failed attempt. After an ack, it ends the token |

`serve` calls the last four for you.

## live

```ts
for await (const rows of layer.live("SELECT id, status FROM runs", { signal })) {
  render(rows);
}
```

It yields the query's rows at once, and again each time they change. Each time you get all of them, at most 1000. It works in Node and in a web page, if the server [allows the page's origin](../guide/running-the-server.md#let-a-web-page-read-it).

- **To stop it,** abort `signal`, or `break` out of the loop.
- **When the connection drops,** it connects again by itself, and yields the rows as they are then.
- **When the server refuses the query,** it throws `StatementFailed`. Only a single `SELECT` works, over events or projections and not `system.*` views.
- **When a page's origin isn't allowed,** the browser hides the reason, so it looks like a server that's down: `live` keeps trying. The browser's console says that it was CORS.

In React, start it in an effect and stop it in the cleanup:

```ts
useEffect(() => {
  const stop = new AbortController();
  void (async () => {
    for await (const rows of layer.live(sql, { signal: stop.signal })) setRows(rows);
  })();
  return () => stop.abort();
}, [layer, sql]);
```

## serve

```ts
await serve(layer, deliver, { type: "webhook", signal });
```

It delivers every subscription to targets of that type until `signal` aborts. Then it gives back the keys it hasn't acked, and waits for the deliveries it has. It picks up new, changed and dropped subscriptions as it goes, from [event streams](../reference/mcp-events.md#eventsstream) that it keeps open. If they drop, it opens them again and catches up.

| option | |
| --- | --- |
| `type` | the target type to serve. Required |
| `signal` | an `AbortSignal` that ends it. Required |
| `targets` | serve only the targets with these names |
| `concurrency` | deliveries at once for each subscription, 10 by default |
| `lease` | how long to lease a key for at a time, 60 by default. It's extended while `deliver` runs |

## deliver

```ts
type Deliver = (subscription: Subscription, lease: Delivery, signal: AbortSignal) => Promise<void>;
```

Call `lease.ack()` once the events are accepted, and resolve when the run is over. Rejecting or resolving without an ack is a failed attempt. `signal` aborts when the lease is lost or the worker is stopping, but not after the ack.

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
| `id`, `token`, `leasedUntil` | the lease itself, the token for `mcp`, and when it ends unless it's extended |

## Threads

`threadId(lease)` resolves to the UUID of the thread to deliver to, for a target type with the option `thread_id TEXT`. [The rules](overview.md#threads) are the ones our own workers have.

`Turns` makes deliveries to one thread wait for each other, within one process:

```ts
const turns = new Turns();
const end = await turns.take(await threadId(lease), signal);
try {
  // run the agent
} finally {
  end();
}
```

## Errors

| error | when |
| --- | --- |
| `StatementFailed` | a statement failed, so nothing in its call took effect |
| `Refused` | the server refused a worker call |
| `LeaseEnded` | the lease is over, so another worker may have the key. It's a kind of `Refused` |

When the server can't be reached, you get the error from `fetch`. `serve` handles that itself and tries again.
