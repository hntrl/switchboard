CREATE TARGET TYPE IF NOT EXISTS codex VERSION 1
  TARGET OPTIONS (repo_path TEXT NOT NULL, sandbox TEXT DEFAULT 'workspace-write')
  SUBSCRIPTION OPTIONS (prompt TEXT NOT NULL);

CREATE TARGET fixer TYPE codex OPTIONS (repo_path = '/workspace');

ALTER TARGET fixer OPTIONS (sandbox = NULL);

CREATE SUBSCRIPTION fix_ci AS
  SELECT * FROM github.check.failed WHERE repo = 'a/b'
  DELIVER TO fixer WITH (prompt = 'Fix it.')
  PARTITION BY repo, number COALESCE AFTER 2 MINUTES FROM POSITION 12;

CREATE SUBSCRIPTION fix_ci AS SELECT * FROM log PARTITION BY repo, number
  DELIVER TO fixer WITH (thread_id = repo, prompt = 'Fix it.', "array" = "null");

ALTER SUBSCRIPTION fix_ci AS SELECT * FROM log MAX ATTEMPTS 3 DELIVER TO fixer;

CREATE SUBSCRIPTION watch AS SELECT * FROM log DELIVER TO current;

CREATE SUBSCRIPTION watch AS SELECT * FROM log DELIVER TO "current";

RESUME KEY fix_ci '["a/b", 7]';

SKIP EVENT fix_ci '' AT 1849302;

SHOW TARGETS;

SHOW TARGET TYPES;

DROP SUBSCRIPTION fix_ci;

DROP TARGET fixer;

DROP TARGET TYPE codex;
