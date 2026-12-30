CREATE EVENT pr.opened VERSION 1 (repo TEXT, number INT);
CREATE EVENT pr.triaged VERSION 1 (repo TEXT, severity TEXT);

CREATE PROJECTION prs AS
  SELECT repo, count(*) AS n, latest_by_position(number) AS last FROM pr.opened GROUP BY repo;

CREATE PROJECTION triaged AS
  SELECT p.repo, p.n, t.severity FROM prs p LEFT JOIN pr.triaged t ON t.repo = p.repo
  WHERE p.n > 1;

CREATE PROJECTION severities AS
  SELECT severity, count(*) AS n, collect_list(repo) AS repos FROM triaged WHERE n > 2
  GROUP BY severity;

CREATE PROJECTION most AS SELECT max(n) AS n FROM severities;

CREATE PROJECTION bursts AS
  SELECT repo, windowstart AS started, collect_list(number) AS numbers FROM pr.opened
  WINDOW SESSION (5 MINUTES) GROUP BY repo;

CREATE AGGREGATE biggest(e pr.opened) (
  STATE = INT, INIT = 0, STEP = 'CASE WHEN e.number > state THEN e.number ELSE state END'
);

SELECT repo, biggest(*) AS biggest FROM pr.opened GROUP BY repo;
