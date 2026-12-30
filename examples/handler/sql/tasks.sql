-- What happens to a task. Nothing here is ever changed: a task is the fold of its events.
CREATE EVENT task.created VERSION 1 (
  task TEXT NOT NULL,
  title TEXT NOT NULL,
  description TEXT,
  kind TEXT CHECK (kind IN ('customer', 'review', 'work')),
  thread TEXT NOT NULL,
  UNIQUE (task)
) DESCRIPTION 'A task was added. `thread` is its home, slack:<channel>:<thread_ts>, where the owner hears about it. Its work runs on a thread of its own, task:<task>.';

CREATE EVENT task.status_changed VERSION 1 (
  task TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('todo', 'in_progress', 'waiting', 'done', 'dropped')),
  next_action TEXT,
  reason TEXT
) DESCRIPTION 'A task moved, or got a new next action.';

CREATE EVENT task.noted VERSION 1 (
  task TEXT NOT NULL, note TEXT NOT NULL
) DESCRIPTION 'Progress, a decision or a blocker, worth keeping.';

CREATE EVENT task.linked VERSION 1 (
  task TEXT NOT NULL, url TEXT NOT NULL
) DESCRIPTION 'A task got a link.';

CREATE EVENT task.reminder_set VERSION 1 (
  task TEXT NOT NULL, reminder TEXT NOT NULL, about TEXT NOT NULL
) DESCRIPTION 'A reminder was set. The subscription named `reminder` delivers it when it is due.';

-- One row per task.
CREATE PROJECTION tasks AS
  SELECT
    task,
    latest_by_position(data ->> 'title') AS title,
    latest_by_position(data ->> 'description') AS description,
    latest_by_position(data ->> 'kind') AS kind,
    latest_by_position(CASE WHEN _event = 'task.created' THEN data ->> 'thread' END) AS thread,
    coalesce(latest_by_position(data ->> 'status'), 'todo') AS status,
    latest_by_position(data ->> 'next_action') AS next_action,
    collect_set(data ->> 'url') AS links
  FROM task.*
  GROUP BY task;

-- What starts a run on a task. A thread is `task:<id>`, `slack:<channel>:<thread_ts>`, or
-- `github:<repo>#<number>` for a review request.
CREATE EVENT thread.message VERSION 1 (
  to_thread TEXT NOT NULL,
  reply_to TEXT,
  body TEXT NOT NULL
) DESCRIPTION 'A message for a task''s thread, which starts a run there. `reply_to` is the thread that gets the final message of that run, if any.';

CREATE EVENT thread.run_ended VERSION 1 (
  thread TEXT NOT NULL,
  reply_to TEXT,
  text TEXT,
  error TEXT
) DESCRIPTION 'A run ended, with its final message or with the error that stopped it.';
