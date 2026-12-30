CREATE EVENT board.task.added VERSION 1 (
  task TEXT NOT NULL,
  title TEXT NOT NULL,
  UNIQUE (task)
) DESCRIPTION 'There is something to do.';

CREATE EVENT board.task.claimed VERSION 1 (
  task TEXT NOT NULL,
  agent TEXT NOT NULL,
  held_until TIMESTAMPTZ NOT NULL
) DESCRIPTION 'An agent asked for a task until a time. This event''s _position is the claim''s id. The projection tasks says if it counted.';

CREATE EVENT board.task.renewed VERSION 1 (
  task TEXT NOT NULL,
  claim BIGINT NOT NULL,
  held_until TIMESTAMPTZ NOT NULL
) DESCRIPTION 'An agent asked to keep its claim for longer. The projection tasks says if it counted.';

CREATE EVENT board.task.completed VERSION 1 (
  task TEXT NOT NULL,
  claim BIGINT NOT NULL
) DESCRIPTION 'An agent finished a task it had claimed. The projection tasks says if it counted.';

CREATE AGGREGATE task_state(e board.task.*) (
  STATE = JSONB,
  INIT = '{}',
  STEP = $$ CASE
    WHEN e._event = 'board.task.added' THEN '{"status": "open"}'

    -- the first to ask gets it, and so does the first to ask once a claim has run out
    WHEN e._event = 'board.task.claimed' AND (state ->> 'status' = 'open'
        OR (state ->> 'status' = 'claimed'
          AND e._recorded_at >= (state ->> 'held_until')::timestamptz))
      THEN jsonb_set(jsonb_set(jsonb_set(e.data,
        '{status}', '"claimed"'),
        '{claim}', to_jsonb(e._position)),
        '{decided_by}', to_jsonb(e._position))

    -- anything else counts only from the claim that has it, and only in time
    WHEN e._event IN ('board.task.renewed', 'board.task.completed')
        AND state ->> 'status' = 'claimed'
        AND state ->> 'claim' = e.data ->> 'claim'
        AND e._recorded_at < (state ->> 'held_until')::timestamptz
      THEN jsonb_set(CASE e._event
          WHEN 'board.task.renewed' THEN jsonb_set(state, '{held_until}', e.data -> 'held_until')
          ELSE jsonb_set(state, '{status}', '"completed"') END,
        '{decided_by}', to_jsonb(e._position))

    ELSE state END $$
);

CREATE PROJECTION tasks AS
  SELECT task,
         max(data ->> 'title') AS title,
         min(_position) AS added,
         task_state(*) ->> 'status' AS status,
         task_state(*) ->> 'agent' AS agent,
         (task_state(*) ->> 'claim')::bigint AS claim,
         (task_state(*) ->> 'held_until')::timestamptz AS held_until,
         (task_state(*) ->> 'decided_by')::bigint AS decided_by
  FROM board.task.*
  GROUP BY task;
