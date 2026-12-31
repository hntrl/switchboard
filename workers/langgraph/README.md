# switchboard-langgraph

Runs LangGraph assistants on Switchboard events. Each key of a subscription is a thread by default, and each delivery is a run.

```sh
# from a checkout: it isn't on PyPI
uv run --package switchboard-langgraph switchboard-langgraph --url http://127.0.0.1:7922
```

Then, in the dialect:

```sql
CREATE TARGET triage TYPE langgraph
  OPTIONS (deployment_url = 'http://127.0.0.1:2024', assistant = 'triage');

CREATE SUBSCRIPTION triage_prs AS
  SELECT * FROM github.pull_request.opened
  PARTITION BY repo, number
  DELIVER TO triage
  WITH (input_map = '{"messages": [{"role": "user", "content": "$title"}]}');
```

It sends every deployment the API key in `LANGSMITH_API_KEY`, and the headers in `DEPLOYMENT_HEADERS`, a JSON object. AGENTS.md says how runs, failures and redeliveries behave.
