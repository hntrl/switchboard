CREATE EVENT agent.triage.pr_triaged VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL,
  severity TEXT CHECK (severity IN ('low', 'high')),
  UNIQUE (repo, number)
) DESCRIPTION 'An agent triaged a pull request.';
