# Codex worker

Delivers subscriptions to targets of type `codex`. It speaks the worker protocol through sdks/ts
and runs Codex with `@openai/codex-sdk`. It never parses SQL or touches Postgres.

## How a delivery maps

| Switchboard | Codex |
| --- | --- |
| a target | a directory (`repo_path`), a `sandbox` and a `model` |
| the SDK's `threadId(lease)`, from the option `thread_id` or else the key | a thread. Codex picks its own id, so the worker keeps that in a file of `--state` |
| a delivery | a turn: the subscription's `prompt`, then the events as JSON |
| the lease's token | a header of the `switchboard` MCP server, mounted for that turn |
| the turn starts (`turn.started`) | ack |
| Codex fails before that | a failed attempt, with Codex's error |
| the turn ends, or fails | the lease's token ends. A failure is logged, not repeated |
| the lease ends, or the worker stops | a turn that hasn't started is aborted. One that has goes on, and the worker waits for it |

- **A redelivery goes on with the thread**, in a new turn. It says which attempt it is, as the
  earlier worker may have died between the start of the turn and its ack. The thread's id is saved as soon as Codex
  says it, so a crash in the first turn doesn't lose it.
- **The state and Codex's own threads belong together.** `--state` is one directory per server,
  and the threads are in `CODEX_HOME`. A thread that's in the first and not in the second fails
  every attempt with "no rollout found", so the key parks. Delete the thread's file to start over.
- **Nobody's there to approve anything.** The approval policy is `never`: what the sandbox
  refuses, fails. Codex would cancel calls to the layer too, so its server is set to `approve`.
- **The token is passed in the environment**, because anyone on the machine can read a command
  line.
- **One turn at a time on a thread**, within one process: `Turns` in sdks/ts. Codex doesn't check,
  so two processes for one target can open the same thread.
- **One turn at a time per subscription** by default, as they'd all edit the same `repo_path`.

## Tests

```sh
cargo xtask sdks codex      # from the repo root
```

The suite replays transcripts of the real `codex` binary, so it needs neither that nor an API key.
tests/transcripts/ has one per test: how the worker started Codex, what each one said, and what the
model was asked. A replay fails when the worker starts Codex another way or tells it something else.
It makes Codex's calls to the layer again, with the token it's given. What differs each time, like a
path or a token, is a name in the file. sdks/ts/tests/transcript.ts does both.

After changing the worker, a test or the SDK's version, record the transcripts again and commit
them. This runs the real binary, on a model that reads its script from the prompt (tests/model.ts).
Do the same in workers/claude, whose chain test also runs Codex:

```sh
pnpm --filter "@switchboard/codex..." install
pnpm --filter "@switchboard/codex..." build
SWITCHBOARD_LIVE=1 pnpm --filter @switchboard/codex test
```
