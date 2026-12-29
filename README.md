# Switchboard

A durable event log for agents, behind one SQL interface. Producers attach, subscriptions route keyed events to typed targets that workers serve by lease, and projections keep durable state.

```sh
cargo xtask db                       # local Postgres; export the URL it prints
cargo run -p switchboard-server      # the `switchboard_run_statement` tool, at http://127.0.0.1:7922/mcp
```

A worker connects the same way. To run LangGraph assistants on events:

```sh
pip install -e sdks/python -e workers/langgraph
switchboard-langgraph                # serves every target of type `langgraph`
```

Pre-alpha, under construction. The event log, attached MCP servers, subscriptions and targets work, and `workers/langgraph` runs LangGraph assistants. Projections don't exist yet. Start with `docs/spec.md` (normative) and `docs/architecture.md`.
