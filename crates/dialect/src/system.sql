-- The layer's own event types, defined before anything is in the log.
CREATE EVENT system.event.created VERSION 1 (
  name TEXT NOT NULL, version INT NOT NULL, definition TEXT NOT NULL
) DESCRIPTION 'An event type was created. `definition` is its CREATE EVENT statement.';

CREATE EVENT system.event.altered VERSION 1 (
  name TEXT NOT NULL, version INT NOT NULL, definition TEXT NOT NULL
) DESCRIPTION 'An event type got a new version. `definition` is its ALTER EVENT statement.';

CREATE EVENT system.event.dropped VERSION 1 (
  name TEXT NOT NULL
) DESCRIPTION 'An event type was dropped. Its events stay in the log.';

CREATE EVENT system.mcp_server.attached VERSION 1 (
  name TEXT NOT NULL, url TEXT NOT NULL, definition TEXT NOT NULL, events TEXT[] NOT NULL, has_token BOOLEAN
) DESCRIPTION 'An MCP server was attached. `definition` is its ATTACH statement without the token, `has_token` says whether there is one, and `events` are the event types it listens to, by the server''s names for them.';

CREATE EVENT system.mcp_server.altered VERSION 1 (
  name TEXT NOT NULL, url TEXT NOT NULL, definition TEXT NOT NULL, events TEXT[] NOT NULL, has_token BOOLEAN
) DESCRIPTION 'An MCP server got another setting, or its event types were read again. The columns are those of system.mcp_server.attached.';

CREATE EVENT system.mcp_server.detached VERSION 1 (
  name TEXT NOT NULL
) DESCRIPTION 'An MCP server was detached. Its events stay in the log.';

CREATE EVENT system.target_type.created VERSION 1 (
  name TEXT NOT NULL, version INT NOT NULL, definition TEXT NOT NULL
) DESCRIPTION 'A target type was created. `definition` is its CREATE TARGET TYPE statement.';

CREATE EVENT system.target_type.altered VERSION 1 (
  name TEXT NOT NULL, version INT NOT NULL, definition TEXT NOT NULL
) DESCRIPTION 'A target type got a new version. The columns are those of system.target_type.created.';

CREATE EVENT system.target_type.dropped VERSION 1 (
  name TEXT NOT NULL
) DESCRIPTION 'A target type was dropped.';

CREATE EVENT system.target.created VERSION 1 (
  name TEXT NOT NULL, type TEXT NOT NULL, options JSONB NOT NULL
) DESCRIPTION 'A target was created. `options` leaves out the ones at their defaults.';

CREATE EVENT system.target.altered VERSION 1 (
  name TEXT NOT NULL, type TEXT NOT NULL, options JSONB NOT NULL
) DESCRIPTION 'A target''s options changed. `options` has every one that is set.';

CREATE EVENT system.target.dropped VERSION 1 (
  name TEXT NOT NULL
) DESCRIPTION 'A target was dropped.';

CREATE EVENT system.subscription.created VERSION 1 (
  name TEXT NOT NULL, query TEXT NOT NULL, partition_by TEXT[],
  deliver_to TEXT NOT NULL, options JSONB, option_columns JSONB,
  coalesce_after INTERVAL, max_attempts INT NOT NULL,
  retry_after INTERVAL NOT NULL, retry_up_to INTERVAL NOT NULL, from_position BIGINT,
  origin TEXT, origin_key TEXT
) DESCRIPTION 'A subscription was created. `origin` and `origin_key` are the subscription and key that `DELIVER TO CURRENT` stands for. `option_columns` names the column that each option gets its value from, for the ones that aren''t constants.';

CREATE EVENT system.subscription.altered VERSION 1 (
  name TEXT NOT NULL, query TEXT NOT NULL, partition_by TEXT[],
  deliver_to TEXT NOT NULL, options JSONB, option_columns JSONB,
  coalesce_after INTERVAL, max_attempts INT NOT NULL,
  retry_after INTERVAL NOT NULL, retry_up_to INTERVAL NOT NULL, from_position BIGINT,
  origin TEXT, origin_key TEXT
) DESCRIPTION 'A subscription was altered. The columns hold its whole new definition.';

CREATE EVENT system.subscription.dropped VERSION 1 (
  name TEXT NOT NULL
) DESCRIPTION 'A subscription was dropped, with the positions of its keys.';

CREATE EVENT system.cron.ticked VERSION 1 (
  schedule TEXT NOT NULL, time_zone TEXT NOT NULL, scheduled_at TIMESTAMPTZ NOT NULL
) DESCRIPTION 'The schedule of a subscription that reads `CRON(…)` came up. There is one for each schedule and time, however many subscriptions read it. `_occurred_at` is `scheduled_at`.';

CREATE EVENT system.key.parked VERSION 1 (
  subscription TEXT NOT NULL, key TEXT NOT NULL, positions BIGINT[] NOT NULL,
  error TEXT, attempts INT
) DESCRIPTION 'A subscription''s key used up its attempts. `positions` are the events it stopped at.';

CREATE EVENT system.projection.created VERSION 1 (
  name TEXT NOT NULL, version INT NOT NULL, definition TEXT NOT NULL
) DESCRIPTION 'A projection was created. `definition` is its CREATE PROJECTION statement.';

CREATE EVENT system.projection.altered VERSION 1 (
  name TEXT NOT NULL, version INT NOT NULL, definition TEXT NOT NULL
) DESCRIPTION 'A projection got a new query, which is read once it has caught up. `definition` is its ALTER PROJECTION statement.';

CREATE EVENT system.projection.dropped VERSION 1 (
  name TEXT NOT NULL
) DESCRIPTION 'A projection was dropped, with its rows.';

CREATE EVENT system.aggregate.created VERSION 1 (
  name TEXT NOT NULL, definition TEXT NOT NULL
) DESCRIPTION 'An aggregate was created. `definition` is its CREATE AGGREGATE statement.';

CREATE EVENT system.error VERSION 1 (
  kind TEXT NOT NULL, name TEXT NOT NULL, outcome TEXT NOT NULL,
  code TEXT NOT NULL, error TEXT NOT NULL,
  position BIGINT, event TEXT, event_id TEXT, key TEXT, payload JSONB
) DESCRIPTION 'Something failed while Switchboard was working by itself. `kind` and `name` say what, such as a subscription, `outcome` is what came of it, `code` is the SQLSTATE that says why, and `error` is the message. The rest is the event it failed on: `position` if it''s in the log, or `event_id`, the sender''s id, and `payload`, the whole message, if it isn''t.';
