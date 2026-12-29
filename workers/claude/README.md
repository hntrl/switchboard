# switchboard-claude

Runs Claude on Switchboard events. Each key of a subscription is a session by default, and each delivery is a query.

```sh
pnpm --filter "@switchboard/claude..." install    # not on npm
pnpm --filter "@switchboard/claude..." build
node workers/claude/dist/src/main.js --url http://127.0.0.1:7922
```

Then, in the dialect:

```sql
CREATE TARGET reviewer TYPE claude
  OPTIONS (repo_path = '/workspace/app', allowed_tools = ARRAY['Read', 'Grep', 'Bash(git *)']);

CREATE SUBSCRIPTION review_fixes AS
  SELECT * FROM agent.ci_fixer.fix_pushed
  PARTITION BY repo, number
  DELIVER TO reviewer
  WITH (prompt = 'Review this fix. Blocking issues only.');
```

Claude uses the login or API key of whoever runs the worker. Anyone who can write a target picks the directory and what Claude may do there, up to `bypassPermissions`, so give the worker its own user or container. AGENTS.md says how sessions, failures and redeliveries behave.
