# Pi worker

Delivers subscriptions to targets of type `pi`. It speaks the worker protocol through sdks/ts and
runs Pi in its own process with `@earendil-works/pi-coding-agent`. It never parses SQL or touches
Postgres.

## How a delivery maps

| Switchboard | Pi |
| --- | --- |
| a target | a directory (`repo_path`), the names of its `tools`, and a `model` as Pi's `--model` takes it |
| the SDK's `threadId(lease)`, from the option `thread_id` or else the key | the session with that id, created if missing |
| a delivery | a prompt: the subscription's `prompt`, then the events as JSON |
| the lease's token | a header of the `switchboard_run` MCP server, registered for that prompt |
| the run starts (`agent_start`) | ack |
| Pi fails before that | a failed attempt, with Pi's error |
| the run ends, or fails | the lease's token ends. A failure is logged, not repeated |
| the lease ends, or the worker stops | a run that hasn't started is aborted. One that has goes on, and the worker waits for it |

- **A redelivery goes on with the session**, in a new prompt. It says which attempt it is, as the
  earlier worker may have died between the start of the run and its ack.
- **Sessions are Pi's files**, by directory. Moving a target's `repo_path` starts new ones.
- **Nothing limits what Pi does** but `tools` and the worker's user. `tools` leaves out every tool
  it doesn't name, except the layer's. `bash` can do anything, so it's no sandbox.
- **Nobody's there to trust a project.** Its `.pi` directory, which can run code, is only loaded if
  the user trusted it in Pi before, or their `defaultProjectTrust` is `always`.
- **The user's own MCP servers and extensions load too.** One named `switchboard` in their mcp.json
  would replace a server the worker gave that name, so the worker's has another.
- **`AgentSessionRuntime` ends a delivery**, as `session.dispose()` alone leaves MCP connections open.
- **One prompt at a time in a session**, within one process: `Turns` in sdks/ts. Pi doesn't check, so
  two processes for one target can open the same session.
- **One prompt at a time per subscription** by default, as they'd all share the same `repo_path`.

## Tests

```sh
cargo xtask sdks pi      # from the repo root
```

They run Pi itself, so nothing stands in for it. tests/model.ts is the model behind it, which reads
its script from the prompt, so they need no API key.
