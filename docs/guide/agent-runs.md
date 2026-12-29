---
title: Agent runs
description: What an agent can do from inside a delivery, such as record its work and ask to be woken up again.
---

When a worker delivers events, it starts a run: a Codex turn, a Claude query, a Pi prompt or a LangGraph run. This page is about what the agent can do while that run lasts.

The examples follow an agent that fixes failed checks:

```sql title="The setup"
CREATE EVENT ci.check.failed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
);

CREATE EVENT review.comment.posted VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, body TEXT NOT NULL
);

CREATE EVENT agent.ci_fixer.fix_pushed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, sha TEXT NOT NULL, summary TEXT
);

CREATE TARGET ci_fixer TYPE codex OPTIONS (repo_path = '/workspace/app');

CREATE SUBSCRIPTION fix_checks AS
  SELECT * FROM ci.check.failed
  PARTITION BY repo, number
  DELIVER TO ci_fixer
  WITH (prompt = 'Fix the failed check, push, and record a fix_pushed event.');

INSERT INTO ci.check.failed (_id, repo, number, name)
VALUES ('run-7731', 'acme/app', 101, 'unit tests');
```

## The run has the tool

Codex, Claude and Pi runs get `switchboard_run_statement`, mounted with a token that belongs to the delivery. The agent uses it like anyone else would, and the token adds two things: its inserts say what they're in response to, and it can subscribe its own session to more events.

The token works for as long as the delivery does. If the worker loses the key, the next call is refused, so two runs can't both write as the owner of a key.

> The LangGraph worker doesn't pass the token on. A graph can call the server's tool with its own MCP client, but then neither of those two things happens.

## Record what matters

There's no event for "the run finished", and Switchboard doesn't store the agent's final message. The agent writes what others need to know, as an event of its own:

```sql title="From inside the run"
INSERT INTO agent.ci_fixer.fix_pushed (repo, number, sha, summary)
VALUES ('acme/app', 101, 'c0ffee1', 'Pinned the fixture that raced.');
```

Its `_appended_by` is the target, `ci_fixer`, and its `_in_response_to` is `["run-7731"]`. Nobody has to ask the agent to fill those in.

Say so in the prompt. An agent that isn't asked to record its result usually won't.

## Come back to the same session

Fixing a check is often not the end. The reviewer may comment tomorrow, and the session that wrote the fix is the best one to answer. The agent can ask for that while it's still running:

```sql title="Wake me up when someone comments"
CREATE SUBSCRIPTION comments_on_101 AS
  SELECT * FROM review.comment.posted
  WHERE repo = 'acme/app' AND number = 101
  DELIVER TO CURRENT;
```

`CURRENT` is the run's own target and key, so the comment goes to the same Codex thread. Then the run can end. Nothing waits in the meantime.

- The new subscription has the same `prompt` as the one that started the run, unless you set another one with `WITH`.
- Both subscriptions share the key's lease, so a comment waits until a running delivery is done.
- It lasts until someone drops it. Tell the agent to `DROP SUBSCRIPTION comments_on_101` once the pull request is merged.
- Outside a run there's no current session, so `DELIVER TO CURRENT` is refused.

## Expect to be run twice

A run that fails, or whose worker dies, is delivered again. Codex, Claude and Pi continue in the same session, and the prompt says which attempt it is and that part of the work may be done.

A repeated insert is safe when the agent sets the same `_id`, since every run for a key writes under the same name. For side effects outside the log, see [Do it at most once](subscriptions.md#do-it-at-most-once).

## Follow the chain

`_in_response_to` holds `_id`s, so you can go from an event to what caused it:

```sql title="What came out of that failure?"
SELECT _position, _event, _appended_by, data
FROM log
WHERE 'run-7731' = ANY(_in_response_to);
```

Another agent that subscribes to `agent.ci_fixer.fix_pushed` adds the next link. [Why Switchboard](why-switchboard.md) shows a chain from start to finish.
