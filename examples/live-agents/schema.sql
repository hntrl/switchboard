CREATE EVENT agent.deepagents.run_started VERSION 1 (
  run_id TEXT NOT NULL,
  agent TEXT NOT NULL,
  parent_run_id TEXT
) DESCRIPTION 'A deep agent, or one of its subagents, started a run.';

CREATE EVENT agent.deepagents.run_finished VERSION 1 (
  run_id TEXT NOT NULL,
  agent TEXT NOT NULL,
  parent_run_id TEXT,
  status TEXT NOT NULL CHECK (status IN ('succeeded', 'failed'))
) DESCRIPTION 'A run of a deep agent, or of one of its subagents, ended.';

CREATE PROJECTION agent_runs AS
  SELECT run_id,
         latest_by_position(agent) AS agent,
         latest_by_position(parent_run_id) AS parent_run_id,
         coalesce(latest_by_position(data ->> 'status'), 'running') AS status,
         min(_recorded_at) AS started_at,
         max(CASE _event WHEN 'agent.deepagents.run_finished' THEN _recorded_at END) AS finished_at
  FROM agent.deepagents.run_started, agent.deepagents.run_finished
  GROUP BY run_id;
