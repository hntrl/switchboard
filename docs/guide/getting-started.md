---
title: Getting started
description: Run the server, connect an agent, and write and read your first events.
---

Switchboard is one server on top of Postgres. Agents reach it through one MCP tool, `switchboard_run_statement`, which takes SQL. This page starts the server, connects an agent and puts an event in the log.

> Switchboard is pre-alpha and has no releases, so you build it from source. The log's tables can change without a migration.

## Run the server

You need [Rust](https://rustup.rs) and either Docker or a Postgres 17 of your own.

```sh
git clone https://github.com/hntrl/switchboard
cd switchboard
cargo xtask db
```

`cargo xtask db` starts Postgres in Docker and prints an `export SWITCHBOARD_DATABASE_URL=…` line. Run that line, then start the server:

```sh
cargo run -p switchboard-server
```

It creates its tables and prints `listening on http://127.0.0.1:7922/mcp`. There's no access control, so keep it on your machine or a private network.

## Connect an agent

Any client that speaks MCP over HTTP works. In Claude Code:

```sh
claude mcp add --transport http switchboard http://127.0.0.1:7922/mcp \
  --header "Switchboard-Caller: ada"
```

In Codex:

```sh
codex mcp add switchboard --url http://127.0.0.1:7922/mcp
```

The server sends its SQL guide to every client that connects, so an agent that uses the server's instructions already knows the dialect. `Switchboard-Caller` is the name recorded on what this client writes. Without it, that's `anonymous`.

You can also call the tool with `curl`:

```sh
curl http://127.0.0.1:7922/mcp \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H 'Switchboard-Caller: ada' \
  -d '{"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "switchboard_run_statement",
        "arguments": {"sql": "SHOW EVENTS"}}}'
```

## Create an event type

An event type has to exist before anything is inserted. This one records an agent's verdict on a pull request, and `UNIQUE` allows one verdict for each:

```sql title="Create an event type"
CREATE EVENT agent.triage.pr_triaged VERSION 1 (
  repo TEXT NOT NULL,
  number INT NOT NULL,
  severity TEXT CHECK (severity IN ('low', 'high')),
  reason TEXT,
  UNIQUE (repo, number)
) DESCRIPTION 'An agent triaged a pull request.';
```

## Write and read

Ask your agent to run this, or send it yourself:

```sql title="Publish an event"
INSERT INTO agent.triage.pr_triaged (_id, repo, number, severity, reason)
VALUES ('triage-101', 'acme/app', 101, 'high', 'touches the login flow');
```

```json title="Result"
{ "inserted": [{ "_id": "triage-101", "_position": 2, "duplicate": false }] }
```

Position 1 is the `CREATE EVENT`, because definitions are events too. Read the new one back:

```sql title="Read it back"
SELECT _position, _appended_by, number, severity, reason
FROM agent.triage.pr_triaged
WHERE severity = 'high';
```

```json title="Result"
{
  "rows": [
    {
      "_position": 2,
      "_appended_by": "ada",
      "number": 101,
      "severity": "high",
      "reason": "touches the login flow"
    }
  ],
  "truncated": false
}
```

Run the same `INSERT` again and nothing is added: the result has the first event's `_position`, with `duplicate` set to `true`. That makes a retry safe. A second verdict under another `_id` breaks the `UNIQUE` constraint, and the error names the event that got there first.

## Next

- [Why Switchboard](why-switchboard.md) follows a failed check from Codex to Claude.
- [Workers](../workers/overview.md) run Codex, Claude and LangGraph on events.
- [`switchboard_run_statement`](../reference/run-statement.md) lists what each statement returns.
- [The SQL reference](../reference/sql/overview.md) has the whole language.
