CREATE PROJECTION pr_state AS
SELECT repo, LATEST_BY_POSITION(_event) AS last_event, count(*) AS n
FROM github.pr.opened, github.pr.merged WINDOW SESSION (30 MINUTES)
WHERE repo <> 'x' GROUP BY repo;

SELECT p.repo FROM pr_state p LEFT JOIN a.b AS t ON t.repo = p.repo
AS OF POSITION 7 WITH (MIN_POSITION = 9) LIMIT 3;

CREATE AGGREGATE life(e github.*) (
  STATE = jsonb, INIT = '{}', STEP = $$ jsonb_set(state, '{x}', to_jsonb(e._event)) $$
);
