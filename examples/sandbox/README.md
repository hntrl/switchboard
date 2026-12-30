# Switchboard in a LangSmith sandbox

One image with a Switchboard server, its [LangGraph worker](../../docs/workers/langgraph.md), and what gets events in and agents through:

- **[bridge/](bridge)** is two MCP servers with events: pull requests on GitHub, and messages in Slack.
- **[proxy.py](proxy.py)** is the only way in. It asks for a token, because Switchboard has no login.
- **[prepare.py](prepare.py)** attaches the two servers and creates a target called `agent`. It creates no subscriptions, so nothing wakes the agent up until the agent subscribes to something, or you do it.

## Start it

1. **Deploy the agent**, so that it has an address.
2. **Create the Slack app** from [slack-app.yaml](slack-app.yaml) at https://api.slack.com/apps, and install it. Under Basic Information, create an app-level token with `connections:write`. Then invite the app to the channels it should read. It has to be an app of its own: one that gets its events at a URL can't also get them over a socket. Without a token everything else still works, and `system.mcp_servers` shows Slack as `retrying`.
3. **Fill in the settings.** Copy `.env.example` to `.env`. The GitHub token only has to read. The events are about the pull requests that involve its owner.
4. **Build the image and start it.** This builds from your last commit, in LangSmith, so you don't need Docker:

   ```sh
   uv run --package switchboard-sandbox --env-file examples/sandbox/.env examples/sandbox/launch.py
   ```

5. **Reach it from your machine.** This is Switchboard itself, with no token to give:

   ```sh
   langsmith sandbox tunnel switchboard --remote-port 7922 --local-port 7922
   ```

   Then [connect your agent](../../docs/guide/getting-started.md#connect-an-agent) as if it ran there.

To change a setting, run step 4 again. It leaves the sandbox and its image as they are. Tokens for GitHub, Slack and the agent count at once. The rest needs a restart: `langsmith sandbox stop switchboard`, then `start`.

An organization whose sandboxes have restricted network access has to allow `api.github.com`, `slack.com`, `*.slack.com` and the agent's host.

## Connect to it

From outside, use the [service URL](https://docs.langchain.com/langsmith/sandbox-service-urls) of port 7940. LangSmith asks for its own token first, then the proxy for one of these:

| token | gets |
| --- | --- |
| `SWITCHBOARD_AGENT_TOKEN` | `/mcp`, with every statement, and `/live` |
| `SWITCHBOARD_OBSERVER_TOKEN` | [MCP Events](../../docs/reference/mcp-events.md) on `/mcp`, and [live reads](../../docs/spec.md#live-reads) on `/live` |

```py
from langsmith.sandbox import Sandboxes

service = Sandboxes().service("switchboard", 7940, expires_in_seconds=86400)
url = f"{service.service_url}mcp"
```

Every request needs the first two of these headers:

| header | value |
| --- | --- |
| `X-Langsmith-Sandbox-Service-Token` | `service.token`. It lasts a day at most, and `service` gets a new one before it runs out. Asking takes a LangSmith key with `sandboxes:read` |
| `Authorization` | `Bearer` and one of the two tokens above |
| `Switchboard-Token` | the run's own token, in a run that Switchboard started. It's in the run's context, as `__switchboard_token__`. What the agent writes then says what it's in response to, and it can use `DELIVER TO CURRENT` |

The observer can't run a statement at all, because the proxy doesn't pass `tools/call` on for it. Its queries go to `/live`, where Switchboard takes one `SELECT` and nothing else. That reads all events, `log` and projections, but no `system.*` view. The `system.*` events say who defined what:

```sh
curl -NG "$URL/live" -H "X-Langsmith-Sandbox-Service-Token: $SERVICE_TOKEN" \
  -H "Authorization: Bearer $SWITCHBOARD_OBSERVER_TOKEN" \
  --data-urlencode "sql=SELECT _position, _event, _appended_by, data FROM log ORDER BY _position DESC LIMIT 20"
```

## What it keeps, and where

The log is in `/data/switchboard` on the sandbox's own disk, which survives a stop or a crash. The sandbox never stops for being idle, and is never deleted by itself.

> Deleting the sandbox deletes the log. To move to a newer image, or for a backup, stop Switchboard and copy `/data` first.

Each program is started again if it dies, and has its own output in `/data/*.log`.

## Who can do what

- **The tokens for GitHub, Slack and the agent aren't in the sandbox.** LangSmith's proxy adds each to requests to its own host. So a target that someone creates with another URL doesn't get the agent's key.
- **The two tokens that the proxy asks for are**, since it has to compare them.
- **The agent can run every statement.** It can change or drop what anyone else defined.
- **Everything the Slack app and the GitHub token can read goes in the log for good**, and events can't be deleted. Choose the channels with that in mind.
- **Anyone who can open a tunnel gets in without a token.** By default that's only whoever created the sandbox.
