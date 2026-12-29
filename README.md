# Switchboard

Build event driven agents. When something happens, Switchboard starts the agent that should handle it. Every agent can look up what happened before.

Once you have more than one agent, something has to decide who starts when, keep them from redoing each other's work, and remember what's been done. Switchboard does that for an ensemble, which is a group of agents working together. An agent says what happened. Switchboard starts whichever one should act on it next, and keeps it all on record.

Underneath is one ordered log with one SQL interface. Producers attach, subscriptions route keyed events to typed targets that workers serve by lease, and projections keep durable state.

```sh
cargo run -p switchboard-server      # the `run_statement` tool, at http://127.0.0.1:7922/mcp
```

That's all of it: the server keeps the log on your disk, in a Postgres of its own that comes with it.

A worker connects the same way. To run LangGraph assistants on events:

```sh
uv run --package switchboard-langgraph switchboard-langgraph    # serves every target of type `langgraph`
```

`workers/codex`, `workers/claude` and `workers/pi` do the same for Codex, Claude and Pi, with a session per key in a checkout of yours.

Pre-alpha, under construction. The event log, attached MCP servers, subscriptions, targets, projections and all four workers work. Start with `docs/guide/getting-started.md`, then `docs/spec.md` (normative) and `docs/architecture.md`.

Licensed under [Apache-2.0](LICENSE).
