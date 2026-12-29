# Pi worker

Delivers subscriptions to targets of type `pi`. It speaks the worker protocol through sdks/ts and
runs Pi in its own process with `@earendil-works/pi-coding-agent`. It never parses SQL or touches
Postgres.

## How a delivery maps

| Switchboard | Pi |
| --- | --- |
| a target | a directory (`repo_path`), the names of its `tools`, and a `model` as Pi's `--model` takes it |
| a key of a subscription | a session, whose id is a hash of the origin and the key, created if missing. The origin is the subscription, or the one whose run made it with `DELIVER TO CURRENT` |
| a delivery | a prompt: the subscription's `prompt`, then the events as JSON |
| the lease's token | a header of the `switchboard_run` MCP server, registered for that prompt |
| the run ends by itself | ack |
| the run ends in an error or at the model's output limit, or can't start | a failed attempt, with Pi's error |
| the lease ends, or the worker stops | the run is aborted |

- **A redelivery goes on with the session**, in a new prompt. It says which attempt it is, as the
  earlier one may have done part of the work. Pi's own retries come first, within an attempt.
- **Sessions are Pi's files**, by directory. Moving a target's `repo_path` starts new ones. Workers
  on several machines need `PI_CODING_AGENT_DIR` on a shared disk.
- **Nothing limits what Pi does** but `tools` and the worker's user. `tools` leaves out every tool
  it doesn't name, except the layer's. `bash` can do anything, so it's no sandbox.
- **Nobody's there to trust a project.** Its `.pi` directory, which can run code, is only loaded if
  the user trusted it in Pi before, or their `defaultProjectTrust` is `always`.
- **The user's own MCP servers and extensions load too.** One named `switchboard` in their mcp.json
  would replace a server the worker gave that name, so the worker's has another.
- **`AgentSessionRuntime` ends a delivery**, as `session.dispose()` alone leaves MCP connections open.
- **One prompt at a time per subscription** by default, as they'd all share the same `repo_path`.

## Tests

```sh
cargo xtask sdks pi      # from the repo root, with SWITCHBOARD_DATABASE_URL set
```

They run Pi itself, so nothing stands in for it. tests/model.ts is the model behind it, which reads
its script from the prompt, so they need no API key.
