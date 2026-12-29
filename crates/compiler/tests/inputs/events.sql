CREATE EVENT agent.triage.pr_triaged VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL,
  severity TEXT CHECK (severity IN ('low', 'high')),
  UNIQUE (repo, number)
);
INSERT INTO agent.triage.pr_triaged (repo, number) VALUES ('a', 1);
SELECT repo FROM agent.triage.pr_triaged;
ALTER EVENT agent.triage.pr_triaged ADD VERSION 2 (
  repo TEXT NOT NULL, number INT NOT NULL, severity TEXT, draft BOOLEAN NOT NULL,
  UNIQUE (repo, number)
) UPCAST FROM 1 AS SELECT *, coalesce(severity, 'low') AS severity, false AS draft;
SELECT * FROM agent.triage.pr_triaged LIMIT 5;
SELECT * FROM agent.triage.pr_triaged@1;
DROP EVENT agent.triage.pr_triaged;
