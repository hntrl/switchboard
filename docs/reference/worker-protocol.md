---
title: Worker protocol
description: The four calls a worker uses to take events and finish them.
---

The [SDKs](../workers/custom.md) use this protocol for you. Read this page to write a worker in another language.

Each call is a JSON-RPC 2.0 request, sent as a `POST` to `/worker`. The `Switchboard-Caller` header is the worker's name. Give each process its own, because `system.keys` shows it.

```sh title="Take a key"
curl http://127.0.0.1:7922/worker \
  -H 'Content-Type: application/json' \
  -H 'Switchboard-Caller: mailer-1' \
  -d '{"jsonrpc": "2.0", "id": 1, "method": "subscriptions/take",
       "params": {"subscription": "announce_deploys", "lease": 60, "wait": 30}}'
```

All times are in seconds.

## subscriptions/take

Leases keys that have events waiting, except ones that [failed just now](#failed-attempts). While a key is leased, nobody else can take it.

| parameter | |
| --- | --- |
| `subscription` | which one to take from. Required |
| `lease` | how long to keep the keys, up to a day. Required |
| `limit` | how many keys, from 1 to 100. 1 by default |
| `wait` | how long to wait for a key if there's none, up to 30. 0 by default |

```json title="Result"
{
  "leases": [
    {
      "lease": "c3fe39b1-e05c-4540-8e62-deca828afb1f",
      "token": "cf17ac93-0659-4cec-b22d-e8971e73d654",
      "key": "api",
      "origin": "announce_deploys",
      "options": { "prompt": "Check the deploy.", "thread_id": null },
      "attempt": 1,
      "leased_until": "2026-01-31T09:31:00.067714Z",
      "positions": [5],
      "events": [{ "service": "api", "version": "1.4.0" }]
    }
  ]
}
```

| field | |
| --- | --- |
| `lease` | the lease's id, for the other calls |
| `token` | for the run you start, [see below](#give-the-run-its-token) |
| `key` | the key, [as text](sql/subscriptions.md#keys-as-text) |
| `origin` | the subscription that the key belongs to. It's another one if this one was made with `DELIVER TO CURRENT` |
| `options` | every option that the target type declares for subscriptions, as [`WITH`](sql/subscriptions.md#with) sets it for these events, or its default |
| `attempt` | 1 on the first try |
| `positions`, `events` | where each event is in the log, and what the subscription's query selects |

If there's nothing to take, `leases` is empty. There's one event for each key, or a batch with `COALESCE AFTER`.

## subscriptions/ack

`{"lease": "…"}`. Your harness has taken the events: moves the key past them and frees it, so its next events can be taken. They won't be delivered again, whatever becomes of the run. The result is `{}`.

If the lease ran out but the key hasn't been freed yet, the `ack` still counts. Repeating it does no harm.

The run's token goes on working. Keep it alive with `extend`, and end it with `release` when the run ends.

## subscriptions/extend

`{"lease": "…", "duration": 60}`. Keeps the key for that long from now, up to a day. After an `ack`, it keeps the run's token instead. The result has the new `leased_until`.

## subscriptions/release

`{"lease": "…", "error": "…"}`. Frees the key without moving it on. With an `error`, it counts as a failed attempt. Without one, such as when the worker is stopping, it doesn't, and the key can be taken again at once.

After an `ack`, `release` ends the run's token and nothing else, with or without an `error`.

### Failed attempts

A `release` with an `error` is a failed attempt, and so is a lease that runs out before its `ack`. The server spaces the attempts out, so a worker doesn't have to: the key can't be taken until the wait in the subscription's [`RETRY AFTER`](sql/subscriptions.md#create-subscription) is over. Other keys go on, and `retry_at` in [`system.keys`](system-objects.md#systemkeys) says when it's due. After `MAX ATTEMPTS`, the key parks. The server records each failed attempt, with your `error`, in [`system.error`](system-objects.md#systemerror).

## Errors

They're JSON-RPC errors, in a response with status 200:

| code | when |
| --- | --- |
| `-32001` | the lease has ended. If you hadn't acked it, stop the work, because another worker may have the key |
| `-32602` | a parameter is wrong, or there's no such subscription |
| `-32601` | there's no such method |
| `-32603` | something failed on the server, such as its database connection. Try again |

## Give the run its token

If your worker starts an agent, give it [`run_statement`](run-statement.md) for that run, with the lease's `token` in a `Switchboard-Token` header. The agent's inserts then say what they're in response to, and `DELIVER TO CURRENT` works. The token works until the run ends: it outlives the `ack`, for as long as you `extend` it. If your worker dies, it runs out. It can't be used to ack, extend or release the lease.

## The life of a worker

1. Run `CREATE TARGET TYPE IF NOT EXISTS …` with the tool.
2. Open an [`events/stream`](mcp-events.md#eventsstream) for each event type that changes them: `created`, `altered` and `dropped`, of both `system.subscription` and `system.target`. Wait for each stream's `notifications/events/active`.
3. Read `system.targets` and `system.subscriptions` for the ones to serve, and again whenever a stream brings an event. If a stream ends, or brings nothing for three heartbeats, open the streams again, waiting longer after each failure, and then read the views again.
4. For each subscription, `take` in a loop. Start the work, and `ack` once it's accepted, or `release` with the error if it can't be.
5. If the run uses the token, `extend` until it ends, then `release`.
6. When stopping, `release` what you haven't acked, without an error.

Never `ack` before the harness has the events: if you crash in between, they're lost. Crashing just after it has them, but before the `ack`, delivers them again.
