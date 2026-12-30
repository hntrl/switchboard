---
title: Write a worker
description: Serve your own kind of target, in TypeScript or Python.
---

A worker is a process that takes events from subscriptions and does something with them. That can be another agent harness, or a plain script that sends an email. The SDKs handle leases, retries and new subscriptions. You write one function.

This page builds a worker that posts to a webhook.

## Name your target type

A target type says which options its targets and subscriptions take. Your worker creates it when it starts:

```sql title="The target type"
CREATE TARGET TYPE IF NOT EXISTS webhook VERSION 1
  TARGET OPTIONS (url TEXT NOT NULL)
  SUBSCRIPTION OPTIONS (title TEXT DEFAULT 'New event');
```

The server checks options against it, so a target without a `url` is refused when it's created, not when it's used. To change the options later, raise `VERSION`.

## Write deliver

The worker calls `deliver` with the subscription and a lease, which holds the events and the subscription's options. Call `lease.ack()` once whatever you deliver to has accepted them, and the key moves on. If `deliver` throws or returns without that, it's a failed attempt, and the message is kept as the error.

```ts title="worker.ts"
import process from "node:process";

import { type Deliver, serve, Switchboard } from "@switchboard/sdk";

const layer = new Switchboard("http://127.0.0.1:7922");

await layer.runStatement(`
  CREATE TARGET TYPE IF NOT EXISTS webhook VERSION 1
    TARGET OPTIONS (url TEXT NOT NULL)
    SUBSCRIPTION OPTIONS (title TEXT DEFAULT 'New event')`);

const deliver: Deliver = async (subscription, lease, signal) => {
  const response = await fetch(subscription.target.options.url as string, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ title: lease.options.title, events: lease.events }),
    signal,
  });
  if (!response.ok) throw new Error(`the webhook answered ${response.status}`);
  await lease.ack();
};

const stop = new AbortController();
process.once("SIGINT", () => stop.abort());
await serve(layer, deliver, { type: "webhook", signal: stop.signal });
```

```py title="worker.py"
import asyncio

import httpx
from switchboard_sdk import Delivery, Subscription, Switchboard, serve

TARGET_TYPE = """
CREATE TARGET TYPE IF NOT EXISTS webhook VERSION 1
  TARGET OPTIONS (url TEXT NOT NULL)
  SUBSCRIPTION OPTIONS (title TEXT DEFAULT 'New event')
"""


async def deliver(subscription: Subscription, lease: Delivery) -> None:
    body = {"title": lease.options["title"], "events": lease.events}
    async with httpx.AsyncClient() as client:
        response = await client.post(subscription.target.options["url"], json=body)
        response.raise_for_status()
    await lease.ack()


async def main() -> None:
    async with Switchboard("http://127.0.0.1:7922") as layer:
        await layer.run_statement(TARGET_TYPE)
        await serve(layer, deliver, type="webhook")


asyncio.run(main())
```

## Try it

With the worker running, create a target and a subscription, then insert an event:

```sql title="Send yourself something"
CREATE EVENT ops.deploy.finished VERSION 1 (service TEXT NOT NULL, version TEXT NOT NULL);

CREATE TARGET my_hook TYPE webhook OPTIONS (url = 'http://127.0.0.1:9000/');

CREATE SUBSCRIPTION announce_deploys AS
  SELECT service, version FROM ops.deploy.finished
  PARTITION BY service
  DELIVER TO my_hook
  WITH (title = 'Deployed');

INSERT INTO ops.deploy.finished (service, version) VALUES ('api', '1.4.0');
```

The server tells the worker about the subscription right away. You don't need to restart it.

## Get it right

- **Ack when it's accepted, not before.** An ack before the harness has the events loses them if the worker dies. There's no need to wait for an agent's run to end: once it has started, recovering it is up to the harness.
- **Return when the run ends.** If an agent uses the tool, stay in `deliver` until it's done, because its token ends with `deliver`.
- **Stop when you're told to.** In TypeScript, pass `signal` on to whatever you call. In Python, `deliver` is cancelled. Once the lease is lost, another worker may have the key. After the ack, nothing stops `deliver`, and a worker that's stopping waits for it.
- **Expect repeats.** A worker can die after the harness accepts and before the ack. `lease.attempt` is above 1 when an earlier try failed, and `lease.positions` identifies the events, so it makes a good idempotency key.
- **Let a subscription pick the thread.** If you run an agent, declare the subscription option `thread_id TEXT`. The SDK's `threadId(lease)` (`thread_id(lease)` in Python) turns it into the UUID of the session to run in, or gives each key its own. Create the session if it doesn't exist. If your harness picks its own ids, store which one stands for it.
- **Take turns on a thread.** Two keys or subscriptions can share one. If your harness can't queue, wait with `Turns` in TypeScript or a lock for each thread in Python.
- **Give an agent the tool.** `layer.mcp(…)` returns an MCP server configuration for one run. Mount it in your harness, and what the agent writes [says what it's in response to](../guide/agent-runs.md).
- **Take long if you need to.** The lease, and then the token, is extended for as long as `deliver` runs.

The two SDK pages list everything else: [TypeScript](typescript-sdk.md) and [Python](python-sdk.md). To write a worker in another language, use [the worker protocol](../reference/worker-protocol.md) directly.
