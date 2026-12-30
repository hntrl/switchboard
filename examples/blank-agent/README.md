# A blank agent

An agent that's told what it has, and not what to do with it. It has a log on Switchboard, where it can define events, keep state and wake itself up. What it makes of that is what you're here to watch. [The guide](../../docs/guide/blank-agent.md) says how to run it, and how to stop it.

It's a [Managed Deep Agent](https://docs.langchain.com/langsmith/python/managed-deep-agents-quickstart), deployed from this folder:

- `agent.py` puts it together, and `instructions.md` is all that it's told
- `tools/switchboard.py` runs its SQL, with the token of the run it's in
- `tools/traces.py` reads the traces of its own runs
- `tools/github.py` opens draft pull requests, if you switch that on
- `sandbox/` has its shell, and the proxy that adds a token to what it reads from GitHub
- `middleware.py` gives it Switchboard's SQL guide, and takes its subagents away
- `stop.py` stops it

The tests run it on a real Switchboard with the real worker, and stand-ins for the model, the deployment, LangSmith and GitHub:

```sh
cargo xtask sdks blank-agent
```
