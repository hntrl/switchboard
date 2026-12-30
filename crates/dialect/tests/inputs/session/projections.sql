CREATE EVENT github.pr.opened VERSION 1 (repo TEXT, number INT, state TEXT, labels TEXT[], extra JSONB);
CREATE EVENT github.pr.merged VERSION 1 (repo TEXT, number INT, state TEXT);
CREATE EVENT agent.t.triaged VERSION 1 (repo TEXT, number BIGINT, severity TEXT);

CREATE PROJECTION prs AS SELECT repo, number, LATEST_BY_POSITION(_event) AS last_event, collect_set(state) AS states FROM github.pr.* GROUP BY repo, number

CREATE PROJECTION prs AS SELECT * FROM log

CREATE PROJECTION open_prs AS SELECT p.repo, p.number, t.severity FROM prs p LEFT JOIN agent.t.triaged t ON p.repo = t.repo AND t.number = p.number WHERE p.last_event <> 'github.pr.merged'

SELECT * FROM prs WHERE number = 1 ORDER BY number

SELECT _sources, last_event FROM prs AS OF POSITION 4

SELECT repo, count(*) AS n, max(number) AS most FROM prs GROUP BY repo ORDER BY count(*) DESC

SELECT count(*) AS n FROM log

SELECT lower(repo) AS r FROM prs

SELECT cuont(*) AS n FROM log

SELECT repo, number FROM github.pr.opened GROUP BY repo

SELECT * FROM github.pr.opened GROUP BY repo

SELECT repo FROM github.pr.opened WHERE count(*) > 1

SELECT max(count(*)) AS n FROM github.pr.opened

SELECT sum(repo) AS n FROM github.pr.opened

SELECT collect_list(_occurred_at) AS n FROM github.pr.opened

SELECT latest_by_position(repo) AS n FROM prs

SELECT repo AS r, count(*) AS n FROM github.pr.opened GROUP BY r

SELECT count(*) AS n FROM github.pr.opened GROUP BY 1

SELECT repo FROM github.pr.opened HAVING count(*) > 1

CREATE PROJECTION busy AS SELECT repo, count(*) AS n FROM github.pr.opened GROUP BY repo HAVING count(*) > 1

CREATE PROJECTION repos AS SELECT DISTINCT repo FROM github.pr.opened

CREATE PROJECTION closed AS SELECT o.repo FROM github.pr.opened o, github.pr.closed c WHERE o.repo = c.repo

SELECT * FROM prs p JOIN agent.t.triaged t ON p.repo = t.repo

SELECT repo FROM prs p JOIN agent.t.triaged t ON p.repo = t.repo

SELECT p.repo FROM prs p JOIN agent.t.triaged t ON p.repo = t.repo OR p.number = t.number

SELECT p.repo FROM prs p JOIN agent.t.triaged t ON p.repo = 'x'

SELECT prs.repo FROM prs JOIN prs ON prs.repo = prs.repo

SELECT a.repo FROM prs a JOIN prs b ON a.repo = b.repo JOIN prs c ON a.repo = c.repo

SELECT p.repo FROM prs p RIGHT JOIN agent.t.triaged t ON p.repo = t.repo

SELECT p.name FROM system.keys p JOIN prs ON p.key = prs.repo

SELECT status, count(*) AS n FROM system.keys GROUP BY status

SELECT * FROM system.keys AS OF POSITION 3

SELECT * FROM prs, github.pr.opened

SELECT * FROM prz

SELECT * FROM nothing_like_it

SELECT repo, WINDOWSTART AS started, count(*) AS n FROM github.pr.opened WINDOW SESSION (5 MINUTES) GROUP BY repo

SELECT repo, count(*) AS n FROM prs WINDOW SESSION (5 MINUTES) GROUP BY repo

SELECT repo, count(*) AS n FROM github.pr.opened WINDOW TUMBLING (5 MINUTES) GROUP BY repo

CREATE PROJECTION p AS SELECT * FROM prs ORDER BY number

CREATE PROJECTION p AS SELECT * FROM prs PARTITION BY number

CREATE PROJECTION p AS SELECT * FROM prs AS OF POSITION 4

CREATE PROJECTION repos AS SELECT repo, count(*) AS n, latest_by_position(number) AS last FROM prs GROUP BY repo; DROP PROJECTION repos

CREATE PROJECTION p AS SELECT t.severity, count(*) AS n FROM prs p JOIN agent.t.triaged t ON p.repo = t.repo GROUP BY t.severity

CREATE PROJECTION p AS SELECT repo AS _repo FROM prs

CREATE PROJECTION p AS SELECT * FROM system.keys

CREATE PROJECTION log AS SELECT * FROM prs

CREATE PROJECTION copy AS SELECT * FROM prs

ALTER PROJECTION prs AS SELECT * FROM copy

ALTER PROJECTION prs AS SELECT number, count(*) AS n FROM github.pr.* GROUP BY number

DROP PROJECTION prs

DROP EVENT agent.t.triaged

ALTER PROJECTION prz AS SELECT * FROM log

CREATE SUBSCRIPTION s AS SELECT * FROM prs DELIVER TO t

DROP SUBSCRIPTION prs

CREATE AGGREGATE life(e github.pr.*) (STATE = jsonb, INIT = '{"status": "none"}', STEP = $$ CASE e._event WHEN 'github.pr.opened' THEN jsonb_set(state, '{status}', '"open"') WHEN 'github.pr.merged' THEN jsonb_set(state, '{state}', to_jsonb(e.state)) ELSE state END $$)

CREATE AGGREGATE life(e github.pr.*) (STATE = INT, INIT = 0, STEP = 'state + 1')

CREATE AGGREGATE count(e github.pr.*) (STATE = INT, INIT = 0, STEP = 'state + 1')

CREATE AGGREGATE tally(e github.pr.*) (STATE = INT, INIT = 'x', STEP = 'state + 1')

CREATE AGGREGATE tally(e github.pr.*) (STATE = INT, INIT = 0, STEP = 'state + ')

CREATE AGGREGATE tally(e github.pr.*) (STATE = INT, INIT = 0, STEP = 'e.repo')

CREATE AGGREGATE tally(e github.pr.*) (STATE = JSONB, INIT = '{}', STEP = $$ jsonb_set(state, 'a', e.repo) $$)

CREATE AGGREGATE tally(e github.pr.*) (STATE = JSONB, INIT = '{}', STEP = $$ jsonb_set(state, '{a}', e.repo) $$)

SELECT repo, life(*) AS life FROM github.pr.opened GROUP BY repo

SELECT repo, life(number) AS life FROM github.pr.opened GROUP BY repo

SELECT life(*) AS life FROM agent.t.triaged

SELECT life(*) AS life FROM prs

CREATE PROJECTION p AS SELECT repo, life(*) AS life FROM prs GROUP BY repo

ALTER EVENT github.pr.opened ADD VERSION 2 (repo TEXT, number INT, state INT) UPCAST FROM 1 AS SELECT repo, number, 1 AS state

ALTER AGGREGATE life

DROP PROJECTION open_prs; DROP PROJECTION copy; DROP PROJECTION prs

CREATE SUBSCRIPTION s AS SELECT * FROM log GROUP BY repo DELIVER TO t

SHOW PROJECTIONS; SHOW EVENTS

SHOW EVENT
