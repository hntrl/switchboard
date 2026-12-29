# Switchboard

A durable event log for agents, behind one SQL interface. Producers attach, subscriptions route keyed events to typed targets that workers serve by lease, and projections keep durable state.

```sh
cargo xtask db                       # local Postgres; export the URL it prints
cargo run -p switchboard-server      # the `switchboard_run_statement` tool, at http://127.0.0.1:7922/mcp
```

Pre-alpha, under construction. The event log and attached MCP servers work; subscriptions, targets and projections don't exist yet. Start with `docs/spec.md` (normative) and `docs/architecture.md`.
