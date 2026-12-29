---
title: Running the server
description: The server's options, what it stores, and what to put in front of it.
---

Switchboard is one process and one Postgres database. There are no releases yet, so you run it from a checkout, as in [Getting started](getting-started.md).

## Options

| option | variable | |
| --- | --- | --- |
| `--database-url` | `SWITCHBOARD_DATABASE_URL` | the Postgres database that holds the log. Required |
| `--listen` | `SWITCHBOARD_LISTEN` | the address to listen on, `127.0.0.1:7922` by default |
| `--allow-host` | | another `Host` to answer to, besides loopback. Repeat it for more |
| `--allow-origin` | `SWITCHBOARD_ALLOW_ORIGIN` | an origin whose web pages can [read the log](#let-a-web-page-read-it), such as `http://localhost:5173`. Repeat it for more, or separate them with commas. None by default |
| `--mcp-tokens` | `SWITCHBOARD_MCP_TOKENS` | a JSON file of tokens for [attached MCP servers](mcp-servers.md#give-it-a-token), by URL |
| `--public-url` | `SWITCHBOARD_PUBLIC_URL` | the `https` address where MCP servers can deliver webhooks |

For example, to build it once and run the binary:

```sh
cargo build --release -p switchboard-server
SWITCHBOARD_DATABASE_URL=postgres://switchboard@db.internal/switchboard \
  target/release/switchboard-server --listen 0.0.0.0:7922 --allow-host switchboard.internal
```

The server creates its tables when it starts. It's pre-alpha, so a newer version may not read an older version's tables, and there are no migrations.

## Keep it private

> There's no access control. Whoever can reach the server can read everything in the log, write to it, and start agents through any target.

- Keep it on loopback or a private network, and never put `/mcp`, `/worker` or `/live` on the internet.
- If other people need it, put a proxy that checks who they are in front.
- `Switchboard-Caller` is a name that the client picks. Don't treat it as proof of who wrote something.
- Don't insert secrets. Events can't be deleted.

The server answers only to a `Host` it knows. That stops web pages from reaching it through a browser, but it isn't access control. If clients connect by a name other than `localhost`, pass it as `--allow-host`.

## What listens where

| path | for |
| --- | --- |
| `/mcp` | agents and people: the `run_statement` tool and MCP Events |
| `/worker` | [workers](../workers/overview.md), which take and finish deliveries |
| `/live` | web pages and other UIs, which [follow a query](projections.md#show-it-on-a-web-page) |
| `/webhooks/mcp` | attached MCP servers that deliver by webhook |

Workers connect to the server, never the other way round, so a worker can run on a laptop or behind a firewall. The only connections the server makes itself are to Postgres and to the MCP servers you attach.

## Let a web page read it

A page can show a projection and keep it up to date, straight from the server. Allow the page's origin, which is the scheme, host and port in its address:

```sh
cargo run -p switchboard-server -- --allow-origin http://localhost:5173
```

> There's no login. Any page on an allowed origin can read everything in the log, for anyone who opens it. Use this on your own machine or a private network, not on the public internet.

- An allowed origin can only read, through `/live`. It can't call `/mcp` or `/worker`.
- An origin has to match exactly, and there are no wildcards. `http://localhost:5173` and `http://127.0.0.1:5173` are different ones.
- If pages reach the server by a name other than `localhost`, pass that with `--allow-host` too.
- A browser opens at most six connections to one server over HTTP/1.1, counted over all its tabs, and each query a page follows holds one. For more, put a proxy that speaks HTTP/2 in front.

## Receive webhooks

Some MCP servers can only deliver to a public address. Forward `/webhooks/mcp`, and nothing else, from an `https` address to the server, then tell it that address:

```sh
cargo run -p switchboard-server -- --public-url https://hooks.example.com
```

Each delivery is signed, and one with a bad signature is refused. Servers that support streaming or polling don't need any of this.

## Look after it

- **Back up the database.** The log is the only thing that can't be rebuilt. Projections come from it, and sessions live with your workers.
- **Watch the disk.** Nothing is ever removed.
- **Restart whenever you need to.** Listeners and projections go on from where they were. Workers reconnect by themselves, though a lease that runs out in the meantime counts as a failed attempt.

These three statements show whether anything needs attention:

```sql title="Is anything stuck?"
SELECT server, event, status, error FROM system.mcp_servers WHERE status <> 'listening';

SELECT name, status, error FROM system.projections WHERE status = 'stopped';

SELECT name, workers_online, backlog FROM system.targets WHERE backlog > 0;
```

A target with a backlog and no `workers_online` needs its worker started.
