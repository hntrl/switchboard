# switchboard-pi

Runs [Pi](https://pi.dev) on Switchboard events. Each key of a subscription is a session by default, and each delivery is a prompt. It needs Node 22.19 or newer.

```sh
pnpm --filter "@switchboard/pi..." install    # not on npm
pnpm --filter "@switchboard/pi..." build
node workers/pi/dist/src/main.js --url http://127.0.0.1:7922
```

Then, in the dialect:

```sql
CREATE TARGET triager TYPE pi
  OPTIONS (repo_path = '/workspace/app', model = 'anthropic/claude-opus-4-5');

CREATE SUBSCRIPTION triage_checks AS
  SELECT * FROM github.check.failed
  PARTITION BY repo, number
  DELIVER TO triager
  WITH (prompt = 'Find out why the check failed.');
```

Pi uses the settings, and the login or API key, of whoever runs the worker. It has no sandbox and asks for no permission: anyone who can write a target picks a directory, and Pi can do there and elsewhere whatever the worker's user can. Give the worker its own user or container. AGENTS.md says how sessions, failures and redeliveries behave.
