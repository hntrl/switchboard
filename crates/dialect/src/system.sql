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
  name TEXT NOT NULL, url TEXT NOT NULL, definition TEXT NOT NULL, events TEXT[] NOT NULL
) DESCRIPTION 'An MCP server was attached. `definition` is its ATTACH statement, and `events` are the event types it listens to, by the server''s names for them.';

CREATE EVENT system.mcp_server.altered VERSION 1 (
  name TEXT NOT NULL, url TEXT NOT NULL, definition TEXT NOT NULL, events TEXT[] NOT NULL
) DESCRIPTION 'An MCP server''s event types were read again. The columns are those of system.mcp_server.attached.';

CREATE EVENT system.mcp_server.detached VERSION 1 (
  name TEXT NOT NULL
) DESCRIPTION 'An MCP server was detached. Its events stay in the log.';
