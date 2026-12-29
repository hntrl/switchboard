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
