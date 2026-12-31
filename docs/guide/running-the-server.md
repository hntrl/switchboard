---
title: Running the server
description: The server's options, what it stores, and what to put in front of it.
---

Switchboard is one program and one data directory. There are no releases yet, so you run it from a checkout, as in [Getting started](getting-started.md).

## Options

| option | variable | |
| --- | --- | --- |
| `--data-dir` | `SWITCHBOARD_DATA_DIR` | the [data directory](#the-data-directory), which holds the log |
| `--database-url` | `SWITCHBOARD_DATABASE_URL` | a Postgres 17 database to use instead, for a managed one |
| `--listen` | `SWITCHBOARD_LISTEN` | the address to listen on, `127.0.0.1:7922` by default |
| `--allow-host` | | another `Host` to answer to, besides loopback. Repeat it for more |
| `--allow-origin` | `SWITCHBOARD_ALLOW_ORIGIN` | an origin whose web pages can [read the log](#let-a-web-page-read-it), such as `http://localhost:5173`. Repeat it for more, or separate them with commas. None by default |
| `--public-url` | `SWITCHBOARD_PUBLIC_URL` | the `https` address where MCP servers can deliver webhooks |

For example, to build it once and run the binary:

```sh
cargo build --release -p switchboard-server
target/release/switchboard-server --data-dir /srv/switchboard \
  --listen 0.0.0.0:7922 --allow-host switchboard.internal
```

The binary is all you need to copy to another machine with the same system.

## The data directory

Everything the server keeps is in one folder, which it creates on the first start. Unless you pass `--data-dir`, that's:

| system | data directory |
| --- | --- |
| Linux | `~/.local/share/switchboard`, or `switchboard` in `$XDG_DATA_HOME` |
| macOS | `~/Library/Application Support/switchboard` |

The log is in a Postgres that comes with the server and runs only while it does. It has no public port, and doesn't touch a Postgres that you have installed. What it says goes to `postgres.log` in the folder.

- **One server at a time.** A second one on the same folder is refused.
- **Not as root.** Postgres won't run as root, so the server won't either. In a container, set a `USER` that owns the folder, and keep the folder on a volume.
- **A newer version may not read it.** It's pre-alpha, so the log's tables can change, and there are no migrations.

## Stop it

Ctrl-C or SIGTERM lets calls that are under way finish, for up to 5 seconds, then stops everything. A crash or a `kill -9` loses nothing that was written: start the server again and it recovers. If its Postgres dies, the server exits with an error, so have whatever runs it start it again.

## Keep it private

> There's no access control. Whoever can reach the server can read everything in the log, write to it, and start agents through any target.

- Keep it on loopback or a private network, and never put `/mcp`, `/worker` or `/live` on the internet.
- If other people need it, put a proxy that checks who they are in front.
- `Switchboard-Caller` is a name that the client picks. Don't treat it as proof of who wrote something.
- Don't insert secrets. Events can't be deleted.

To run it in a LangSmith sandbox, with a proxy that has one token for an agent and another for an operator with the same access, see [examples/sandbox](../../examples/sandbox/README.md).

The server answers only to a `Host` it knows. That stops web pages from reaching it through a browser, but it isn't access control. If clients connect by a name other than `localhost`, pass it as `--allow-host`.

## What listens where

| path | for |
| --- | --- |
| `/mcp` | agents and people: the `run_statement` tool and MCP Events |
| `/worker` | [workers](../workers/overview.md), which take and finish deliveries |
| `/live` | web pages and other UIs, which [follow a query](projections.md#show-it-on-a-web-page) |
| `/webhooks/mcp` | attached MCP servers that deliver by webhook |

Workers connect to the server, never the other way round, so a worker can run on a laptop or behind a firewall. The only connections the server makes to other machines are to the MCP servers you attach, and to Postgres if you pass `--database-url`.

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

- **Back up the data directory.** Stop the server first, then copy the whole folder. With `--database-url`, back up that database instead. The log is the only thing that can't be rebuilt. Projections come from it, and sessions live with your workers.
- **Watch the disk.** Nothing is ever removed.
- **Restart whenever you need to.** Listeners and projections go on from where they were. Workers reconnect by themselves, though a lease that runs out in the meantime counts as a failed attempt.

These statements show whether anything needs attention:

```sql title="Is anything stuck?"
SELECT server, event, status, error FROM system.mcp_servers WHERE status <> 'listening';

SELECT name, status, error FROM system.projections WHERE status = 'stopped';

SELECT name, workers_online, backlog FROM system.targets WHERE backlog > 0;
```

A target with a backlog and no `workers_online` needs its worker started.

Every failure that Switchboard meets is also in the log, so you can see what happened while you weren't looking, or [subscribe to it](subscriptions.md#when-a-delivery-fails):

```sql title="What went wrong lately?"
SELECT _recorded_at, kind, name, outcome, code, error
FROM system.error
ORDER BY _position DESC
LIMIT 20;
```
