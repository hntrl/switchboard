# A worker agent

An agent that's told what it has, and not what to do with it. It has a log on Switchboard, where it can define events, keep state and wake itself up. What it makes of that is what you're here to watch. [The guide](../../docs/guide/worker-agent.md) says how to run it, and how to stop it.

It's a [Managed Deep Agent](https://docs.langchain.com/langsmith/python/managed-deep-agents-quickstart), deployed from this folder:

- `agent.py` puts it together, `instructions.md` is what it's told, and `skills/` has a copy of [the `switchboard` skill](../../skills/switchboard/SKILL.md)
- `models.py` says which model answers: the one a run names, or the default
- `tools/switchboard.py` runs its SQL, with the token of the run it's in
- `tools/github.py` reads GitHub, and opens draft pull requests if you switch that on
- `tools/issues.py` lets it say that something is in its way
- `repos.py` says which repos and paths those can use
- `identity.py` lets in only who has its secret
- `sandbox/` has its shell, with the LangSmith CLI, and the proxy rules that give `git` and the CLI access
- `middleware.py` calls the model a run names, and takes its subagents away
- `stop.py` stops it

The tests run it on a real Switchboard with the real worker, and stand-ins for the model, the deployment, LangSmith and GitHub:

```sh
cargo xtask sdks worker-agent
```
