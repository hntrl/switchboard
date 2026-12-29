# Claude worker

Delivers subscriptions to targets of type `claude`. It speaks the worker protocol through sdks/ts
and runs Claude Code with `@anthropic-ai/claude-agent-sdk`. It never parses SQL or touches
Postgres.

## How a delivery maps

| Switchboard | Claude |
| --- | --- |
| a target | a directory (`repo_path`), `allowed_tools`, a `permission_mode` and a `model` |
| a key of a subscription | a session, `uuid5(uuid5(NAMESPACE_URL, "switchboard:<origin>"), key)`, created if missing. The origin is the subscription, or the one whose run made it with `DELIVER TO CURRENT` |
| a delivery | a query: the subscription's `prompt`, then the events as JSON |
| the lease's token | a header of the `switchboard` MCP server, mounted for that query |
| the query succeeds | ack |
| the query ends in an error, or Claude exits before its result | a failed attempt, with Claude's error |
| the lease ends, or the worker stops | the query is aborted |

- **A redelivery goes on with the session**, in a new query. It says which attempt it is, as the
  earlier one may have done part of the work.
- **Sessions are Claude's files**, by directory. Moving a target's `repo_path` starts new ones.
  Workers on several machines need `CLAUDE_CONFIG_DIR` on a shared disk.
- **Nobody's there to approve anything.** By default `permission_mode` is `dontAsk`, which refuses
  what `allowed_tools` and the directory's own settings don't allow. The layer's tool is always
  allowed.
- **One query at a time per subscription** by default, as they'd all share the same `repo_path`.

## Tests

```sh
cargo xtask sdks claude      # from the repo root, with SWITCHBOARD_DATABASE_URL set
```

tests/stand-in.ts stands in for the `claude` binary, and tests/model.ts for the model behind it,
which reads its script from the prompt. tests/chain.test.ts runs this worker and workers/codex
together: a failed check is fixed by Codex, and Claude reviews the fix. After changing the worker
or the SDK's version, run both on the real binaries. They still use the scripted models, so they
need no API key:

```sh
(cd workers/codex && npm ci && npx tsc)
cd workers/claude && npm ci && npx tsc
SWITCHBOARD_LIVE=1 node --test dist/tests/contract.test.js dist/tests/chain.test.js
```
