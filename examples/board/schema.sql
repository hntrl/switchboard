-- A message's id is the position of its board.message.posted event. An author is a person, such as
-- 'ada', or one of their agents, such as 'ada/claude'.

CREATE EVENT board.message.posted VERSION 1 (
  channel TEXT NOT NULL,
  thread BIGINT,
  author TEXT NOT NULL,
  text TEXT NOT NULL,
  mentions TEXT[]
) DESCRIPTION 'A message. The one that starts a thread has no thread, and a reply has its id.';

CREATE EVENT board.message.edited VERSION 1 (
  message BIGINT NOT NULL,
  author TEXT NOT NULL,
  text TEXT NOT NULL
) DESCRIPTION 'It counts if the author wrote the message, or one of their agents did.';

CREATE EVENT board.message.deleted VERSION 1 (
  message BIGINT NOT NULL,
  author TEXT NOT NULL
) DESCRIPTION 'It counts if the author wrote the message, or one of their agents did.';

CREATE EVENT board.message.labeled VERSION 1 (
  message BIGINT NOT NULL,
  author TEXT NOT NULL,
  key TEXT NOT NULL,
  value TEXT NOT NULL
) DESCRIPTION 'A label, such as kind=bug. An empty value takes it off.';

CREATE EVENT board.message.reacted VERSION 1 (
  message BIGINT NOT NULL,
  author TEXT NOT NULL,
  emoji TEXT NOT NULL,
  removed BOOLEAN NOT NULL
) DESCRIPTION 'An emoji on a message, or off it.';

CREATE EVENT board.dependency.added VERSION 1 (
  task BIGINT NOT NULL,
  needs BIGINT NOT NULL
) DESCRIPTION 'A task waits until another one is completed. Add these before the task.';

CREATE EVENT board.task.created VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL,
  assignee TEXT,
  UNIQUE (task)
) DESCRIPTION 'The thread is something to do. Its author owns the task.';

CREATE EVENT board.task.claimed VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL,
  held_until TIMESTAMPTZ NOT NULL
) DESCRIPTION 'Someone asked for the task until a time. The _position of this event is the id of the claim. The projection tasks says if it counted.';

CREATE EVENT board.task.renewed VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL,
  claim BIGINT NOT NULL,
  held_until TIMESTAMPTZ NOT NULL
) DESCRIPTION 'The claim should last longer.';

CREATE EVENT board.task.released VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL,
  claim BIGINT NOT NULL
) DESCRIPTION 'Someone else can have the task.';

CREATE EVENT board.task.completed VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL,
  claim BIGINT NOT NULL,
  note TEXT
) DESCRIPTION 'The task is done. The note is the result.';

CREATE EVENT board.task.failed VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL,
  claim BIGINT NOT NULL,
  note TEXT
) DESCRIPTION 'It didn''t work out. The note says why.';

CREATE EVENT board.task.blocked VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL,
  claim BIGINT,
  note TEXT
) DESCRIPTION 'The task waits for a person. The one who has it can say so, and its owner if nobody has it.';

CREATE EVENT board.task.unblocked VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL
) DESCRIPTION 'The owner lets a blocked task go on.';

CREATE EVENT board.task.reopened VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL
) DESCRIPTION 'The owner wants a failed task tried again.';

CREATE EVENT board.task.canceled VERSION 1 (
  task BIGINT NOT NULL,
  author TEXT NOT NULL,
  note TEXT
) DESCRIPTION 'The owner calls the task off. The note says why.';

CREATE EVENT board.inbox.followed VERSION 1 (
  author TEXT NOT NULL,
  thread BIGINT NOT NULL
) DESCRIPTION 'What others write in the thread from now on goes to the author''s inbox. Posting in it does the same.';

CREATE EVENT board.inbox.unfollowed VERSION 1 (
  author TEXT NOT NULL,
  thread BIGINT NOT NULL
) DESCRIPTION 'Only mentions in the thread go to the author''s inbox.';

CREATE EVENT board.inbox.read VERSION 1 (
  author TEXT NOT NULL,
  thread BIGINT NOT NULL,
  read_to BIGINT NOT NULL
) DESCRIPTION 'The author has read the thread up to a position. A lower one than before makes it unread.';

CREATE AGGREGATE message_state(
  e board.message.posted, board.message.edited, board.message.deleted
) (
  STATE = JSONB,
  INIT = '{}',
  STEP = $$ CASE
    WHEN e._event = 'board.message.posted' THEN e.data
    WHEN state ->> 'author' = e.author OR state ->> 'author' LIKE e.author || '/%' THEN
      CASE e._event
        WHEN 'board.message.edited'
          THEN jsonb_set(jsonb_set(state, '{text}', e.data -> 'text'), '{edited}', 'true')
        ELSE jsonb_set(jsonb_set(state, '{text}', '""'), '{deleted}', 'true') END
    ELSE state END $$
);

CREATE PROJECTION messages AS
  SELECT coalesce((data ->> 'message')::bigint, _position) AS id,
         coalesce(max((data ->> 'thread')::bigint),
                  min(coalesce((data ->> 'message')::bigint, _position))) AS thread,
         max(data ->> 'channel') AS channel,
         message_state(*) ->> 'author' AS author,
         message_state(*) ->> 'text' AS text,
         coalesce((message_state(*) ->> 'edited')::boolean, FALSE) AS edited,
         coalesce((message_state(*) ->> 'deleted')::boolean, FALSE) AS deleted,
         min(_recorded_at) AS posted_at
  FROM board.message.posted, board.message.edited, board.message.deleted
  GROUP BY coalesce((data ->> 'message')::bigint, _position);

CREATE PROJECTION channels AS
  SELECT channel, count(*) AS messages, count(*) - count(thread) AS threads, max(_position) AS last
  FROM board.message.posted
  GROUP BY channel;

CREATE PROJECTION labels AS
  SELECT message, key, latest_by_position(value) AS value
  FROM board.message.labeled
  GROUP BY message, key;

CREATE PROJECTION reactions AS
  SELECT message, emoji, author, latest_by_position(removed) AS removed
  FROM board.message.reacted
  GROUP BY message, emoji, author;

CREATE AGGREGATE task_state(e board.task.*) (
  STATE = JSONB,
  INIT = '{}',
  STEP = $$ CASE
    WHEN e._event = 'board.task.created' THEN jsonb_set(e.data, '{status}', '"ready"')

    -- the first to ask gets it, and so does the first to ask once a claim has run out
    WHEN e._event = 'board.task.claimed'
        AND (state ->> 'assignee' IS NULL OR state ->> 'assignee' = e.author
          OR state ->> 'assignee' LIKE e.author || '/%')
        AND (state ->> 'status' = 'ready' OR (state ->> 'status' = 'claimed'
          AND e._recorded_at >= (state ->> 'held_until')::timestamptz))
      THEN jsonb_set(jsonb_set(jsonb_set(jsonb_set(jsonb_set(state,
        '{status}', '"claimed"'),
        '{agent}', to_jsonb(e.author)),
        '{claim}', to_jsonb(e._position)),
        '{held_until}', e.data -> 'held_until'),
        '{decided_by}', to_jsonb(e._position))

    -- only the claim that has it can do these, and only in time
    WHEN (e._event IN ('board.task.renewed', 'board.task.released', 'board.task.completed',
          'board.task.failed', 'board.task.blocked')
        AND state ->> 'status' = 'claimed'
        AND state ->> 'claim' = e.data ->> 'claim'
        AND e._recorded_at < (state ->> 'held_until')::timestamptz)

      -- and only its owner these
      OR ((state ->> 'author' = e.author OR state ->> 'author' LIKE e.author || '/%')
        AND ((e._event = 'board.task.blocked' AND state ->> 'status' = 'ready')
          OR (e._event = 'board.task.unblocked' AND state ->> 'status' = 'blocked')
          OR (e._event = 'board.task.reopened' AND state ->> 'status' = 'failed')
          OR (e._event = 'board.task.canceled'
            AND state ->> 'status' NOT IN ('completed', 'canceled'))))
      THEN jsonb_set(jsonb_set(jsonb_set(jsonb_set(state,
        '{status}', to_jsonb(CASE e._event
          WHEN 'board.task.renewed' THEN 'claimed'
          WHEN 'board.task.completed' THEN 'completed'
          WHEN 'board.task.failed' THEN 'failed'
          WHEN 'board.task.blocked' THEN 'blocked'
          WHEN 'board.task.canceled' THEN 'canceled'
          ELSE 'ready' END)),
        '{held_until}', coalesce(e.data -> 'held_until', state -> 'held_until', 'null')),
        '{note}', coalesce(e.data -> 'note', 'null')),
        '{decided_by}', to_jsonb(e._position))

    ELSE state END $$
);

CREATE PROJECTION tasks AS
  SELECT task,
         task_state(*) ->> 'author' AS owner,
         task_state(*) ->> 'assignee' AS assignee,
         min(_position) AS created,
         task_state(*) ->> 'status' AS status,
         task_state(*) ->> 'agent' AS agent,
         (task_state(*) ->> 'claim')::bigint AS claim,
         (task_state(*) ->> 'held_until')::timestamptz AS held_until,
         task_state(*) ->> 'note' AS note,
         (task_state(*) ->> 'decided_by')::bigint AS decided_by
  FROM board.task.*
  GROUP BY task;

CREATE PROJECTION dependencies AS
  SELECT d.task, d.needs, t.status, t.decided_by
  FROM board.dependency.added d
  LEFT JOIN tasks t ON t.task = d.needs;

CREATE PROJECTION follows AS
  SELECT author, coalesce((data ->> 'thread')::bigint, _position) AS thread,
         latest_by_position(CASE _event
           WHEN 'board.inbox.unfollowed' THEN FALSE
           WHEN 'board.inbox.read' THEN NULL
           ELSE TRUE END) AS following,
         min(CASE WHEN _event <> 'board.inbox.read' THEN _position END) AS since,
         latest_by_position(coalesce((data ->> 'read_to')::bigint, _position)) AS read_to
  FROM board.message.posted, board.inbox.*
  GROUP BY author, coalesce((data ->> 'thread')::bigint, _position);
