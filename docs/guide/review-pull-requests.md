---
title: Review pull requests
description: Have Claude review what Codex does on GitHub, each time it does something.
---

When one agent writes the code, you may want another one to review it. This page has Claude review every pull request that Codex works on. Codex doesn't have to know, and you don't have to ask each time.

## Attach GitHub

```sql title="Attach GitHub"
ATTACH MCP SERVER github URL 'https://github.example.com/mcp'
  LISTEN pull_request.opened,
         pull_request.synchronize,
         pull_request_review.submitted;
```

> The URL and these events are examples. The server has to offer [MCP Events](mcp-servers.md), so check that yours does. If it doesn't, have a webhook handler `CREATE` the event types and `INSERT` the events.

The events here have the names that GitHub's webhooks use, and `synchronize` means that someone pushed. Each has a `repo`, a `number` and a `sender`, which is the account that did it.

## Send Codex's events to Claude

Tell your agent what you want: when Codex opens a pull request or pushes to one, have Claude review it. It needs a place for Claude to work:

```sql title="Where Claude works"
CREATE TARGET reviewer TYPE claude OPTIONS (
  repo_path = '/workspace/app',
  allowed_tools = ARRAY['Read', 'Grep', 'Bash(gh pr *)']
);
```

And a subscription that picks out what Codex did:

```sql title="Claude reviews Codex"
CREATE SUBSCRIPTION review_codex AS
  SELECT * FROM github.*
  WHERE sender = 'acme-codex'
  PARTITION BY repo, number
  DELIVER TO reviewer
  WITH (prompt = 'Review this pull request on GitHub.');
```

`acme-codex` is the GitHub account that Codex uses here. If it pushes as you, your own events match too, so give it an account of its own.

`PARTITION BY` gives each pull request its own Claude session. On the second push, Claude still knows what it said about the first.

## See what gets through

To try it without GitHub, insert some events. Ada opens a pull request, Codex opens another, Claude reviews that one, and Codex pushes again:

```sql title="Things happen on GitHub"
INSERT INTO github.pull_request.opened (repo, number, sender)
VALUES ('acme/app', 101, 'ada'), ('acme/app', 102, 'acme-codex');

INSERT INTO github.pull_request_review.submitted (repo, number, sender)
VALUES ('acme/app', 102, 'acme-claude');

INSERT INTO github.pull_request.synchronize (repo, number, sender)
VALUES ('acme/app', 102, 'acme-codex');
```

Claude gets the second event and the last one. Ada's isn't from Codex, and neither is Claude's own review, so a review never starts another. For that, Claude needs an account of its own as well.

Everything is in the log, including what wasn't delivered:

```sql title="What happened on GitHub?"
SELECT _event, number, sender FROM github.*;
```

```json title="What happened"
{
  "rows": [
    { "_event": "github.pull_request.opened", "number": 101, "sender": "ada" },
    { "_event": "github.pull_request.opened", "number": 102, "sender": "acme-codex" },
    { "_event": "github.pull_request_review.submitted", "number": 102, "sender": "acme-claude" },
    { "_event": "github.pull_request.synchronize", "number": 102, "sender": "acme-codex" }
  ],
  "truncated": false
}
```

## Next

- [Why Switchboard](why-switchboard.md) goes further: Codex fixes a failed check, and its own record of the fix starts the review.
- [The Claude worker](../workers/claude.md) has the options of the target, and how to start it.
