ALTER EVENT agent.triage.pr_triaged ADD VERSION 2 (repo TEXT, draft BOOLEAN)
  UPCAST FROM 1 AS SELECT *, false AS draft;
