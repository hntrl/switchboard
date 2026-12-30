# Claude worker

Delivers subscriptions to targets of type `claude`. It speaks the worker protocol through sdks/ts
and runs Claude Code with `@anthropic-ai/claude-agent-sdk`. It never parses SQL or touches
Postgres.

## How a delivery maps

| Switchboard | Claude |
| --- | --- |
| a target | a directory (`repo_path`), `allowed_tools`, a `permission_mode` and a `model` |
| the SDK's `threadId(lease)`, from the option `thread_id` or else the key | the session with that id, created if missing |
| a delivery | a query: the subscription's `prompt`, then the events as JSON |
| the lease's token | a header of the `switchboard` MCP server, mounted for that query |
| the session starts (`system/init`) | ack |
| Claude fails before that | a failed attempt, with Claude's error |
| the query ends, or fails | the lease's token ends. A failure is logged, not repeated |
| the lease ends, or the worker stops | a query that hasn't started is aborted. One that has goes on, and the worker waits for it |

- **A redelivery goes on with the session**, in a new query. It says which attempt it is, as the
  earlier worker may have died between the start of the query and its ack.
- **Sessions are Claude's files**, by directory. Moving a target's `repo_path` starts new ones.
- **Nobody's there to approve anything.** By default `permission_mode` is `dontAsk`, which refuses
  what `allowed_tools` and the directory's own settings don't allow. The layer's tool is always
  allowed.
- **One query at a time in a session**, within one process: `Turns` in sdks/ts. Claude doesn't check,
  so two processes for one target can open the same session.
- **One query at a time per subscription** by default, as they'd all share the same `repo_path`.

## Tests

```sh
cargo xtask sdks claude      # from the repo root
```

The suite replays transcripts of the real `claude` binary, so it needs neither that nor an API key.
tests/transcripts/ has one per test: how the worker started Claude, what each one said, and what the
model was asked. A replay fails when the worker starts Claude another way or tells it something else.
It makes Claude's calls to the layer again, with the token it's given. What differs each time, like a
path or a token, is a name in the file. sdks/ts/tests/transcript.ts does both.

tests/chain.test.ts runs this worker and workers/codex together: a failed check is fixed by Codex,
and Claude reviews the fix. Its other transcript is in workers/codex.

After changing the worker, a test or the SDK's version, record the transcripts again and commit
them. This runs the real binaries, on models that read their script from the prompt (tests/model.ts):

```sh
pnpm --filter "@switchboard/claude..." install
pnpm --filter "@switchboard/claude..." build
SWITCHBOARD_LIVE=1 pnpm --filter @switchboard/claude test
```
