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
| the turn completes | ack |
| the turn fails, or Codex exits before the end of it | a failed attempt, with Codex's error |
| the lease ends, or the worker stops | the turn is aborted |

- **A redelivery goes on with the thread**, in a new turn. It says which attempt it is, as the
  earlier one may have pushed a commit before it died. The thread's id is saved as soon as Codex
  says it, so a crash in the first turn doesn't lose it.
- **The state and Codex's own threads belong together.** `--state` is one directory per server,
  and the threads are in `CODEX_HOME`. A thread that's in the first and not in the second fails
  every attempt with "no rollout found", so the key parks. Delete the thread's file to start over.
  Workers on several machines need both on a shared disk.
- **Nobody's there to approve anything.** The approval policy is `never`: what the sandbox
  refuses, fails. Codex would cancel calls to the layer too, so its server is set to `approve`.
- **The token is passed in the environment**, because anyone on the machine can read a command
  line.
- **One turn at a time on a thread**, within one process: `Turns` in sdks/ts. Codex doesn't check.
- **One turn at a time per subscription** by default, as they'd all edit the same `repo_path`.

## Tests

```sh
cargo xtask sdks codex      # from the repo root
```

tests/stand-in.ts stands in for the `codex` binary, and tests/model.ts for the model behind it,
which reads its script from the prompt. After changing the worker or the SDK's version, run the
same suite on the real binary. It still uses the scripted model, so it needs no API key:

```sh
pnpm --filter "@switchboard/codex..." install
pnpm --filter "@switchboard/codex..." build
SWITCHBOARD_LIVE=1 pnpm --filter @switchboard/codex test
```
