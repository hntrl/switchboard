# switchboard-codex

Runs Codex on Switchboard events. Each key of a subscription is a thread by default, and each delivery is a turn.

```sh
pnpm --filter "@switchboard/codex..." install    # not on npm
pnpm --filter "@switchboard/codex..." build
node workers/codex/dist/src/main.js --url http://127.0.0.1:7922
```

Then, in the dialect:

```sql
CREATE TARGET ci_fixer TYPE codex OPTIONS (repo_path = '/workspace/app');

CREATE SUBSCRIPTION fix_checks AS
  SELECT * FROM github.check.failed
  PARTITION BY repo, number
  DELIVER TO ci_fixer
  WITH (prompt = 'Fix the failed check and push.');
```

Codex uses the login or API key of whoever runs the worker. Anyone who can write a target picks the directory and the sandbox it runs in, up to `danger-full-access`, so give the worker its own user or container. AGENTS.md says how threads, failures and redeliveries behave.
