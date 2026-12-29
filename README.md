# Switchboard

Build event-driven agents. A check fails and Codex starts on the fix. Codex pushes and Claude starts the review. Each can look up what happened before.

Underneath is one ordered log with one SQL interface. Producers attach, subscriptions route keyed events to typed targets that workers serve by lease, and projections keep durable state.

```sh
cargo xtask db                       # local Postgres; export the URL it prints
cargo run -p switchboard-server      # the `run_statement` tool, at http://127.0.0.1:7922/mcp
```

A worker connects the same way. To run LangGraph assistants on events:

```sh
uv run --package switchboard-langgraph switchboard-langgraph    # serves every target of type `langgraph`
```

`workers/codex`, `workers/claude` and `workers/pi` do the same for Codex, Claude and Pi, with a session per key in a checkout of yours.

Pre-alpha, under construction. The event log, attached MCP servers, subscriptions, targets, projections and all four workers work. Start with `docs/guide/getting-started.md`, then `docs/spec.md` (normative) and `docs/architecture.md`.

Licensed under [Apache-2.0](LICENSE).
