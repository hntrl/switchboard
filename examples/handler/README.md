# Handler

An agent that looks after one person's tasks. You tell it what's on your plate in Slack, and it does the work in threads of its own. [The guide](../../docs/guide/task-handler.md) explains how it works and how to run it.

It's one [Managed Deep Agent](https://docs.langchain.com/langsmith/python/managed-deep-agents-quickstart), deployed from this folder:

- `agent.py` puts it together, and `instructions.md` and `skills/` say how it works
- `channels/slack.py` starts a run for what you say in Slack, and `channels/switchboard.py` for what Switchboard delivers
- `middleware.py` checks who starts a run, logs how it ended, and has every Slack message of yours answered
- `tools/slack.py` has the tools it writes in Slack with
- `sandbox/` has its shell, and the tokens that are added outside it

And what runs beside Switchboard:

- `sql/` has the tasks, the messages between threads, and what starts a run
- `worker.py` posts deliveries to the deployment
- `bridge/` brings in GitHub as an MCP server with events
- `proxy.py` lets the agent reach Switchboard

The tests run it on a real Switchboard, with stand-ins for Slack, GitHub, the deployment and the model:

```sh
cargo xtask sdks handler
```
