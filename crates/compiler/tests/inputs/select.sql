CREATE EVENT github.pr.opened VERSION 1 (
  repo TEXT, number INT, "o'dd ""name" TEXT, at TIMESTAMPTZ, wait INTERVAL, body JSONB,
  tags TEXT[], sizes INT[], ratio DOUBLE PRECISION
);
CREATE EVENT github.pr.closed VERSION 1 (repo TEXT, number INT);
SELECT * FROM log WHERE _event = 'it''s' AND _position > 5;
SELECT repo, data FROM github.* WHERE number = 1;
SELECT data->'a'->0->>'b' AS b, (data->>'n')::BIGINT AS n FROM log ORDER BY n DESC, _event;
SELECT "o'dd ""name", at, wait, body, tags, sizes FROM github.pr.opened
WHERE at >= '2026-01-31' AND wait < '5 minutes' AND body = '{"a": 1}' AND 'x' = ANY(tags)
  AND repo > 'm' AND NOT (ratio * 2 = number) AND number NOT IN (1, 2) AND at IS NOT NULL;
SELECT CASE number WHEN 1 THEN 'one' ELSE repo END AS name FROM github.pr.opened;
SELECT lower(repo) || '#' || number AS label, greatest(repo, 'm') AS late, trim(repo) AS t,
  substring(repo, 2, 3) AS part, round(ratio) AS n, nullif(repo, '') AS known
FROM github.pr.opened
WHERE number BETWEEN 1 AND 9 AND repo NOT LIKE '%\_%' AND repo ILIKE 'É%';
SELECT DISTINCT repo AS r FROM github.* WHERE number > 1 ORDER BY r LIMIT 5 OFFSET 10;
SELECT repo, count(*) AS n FROM github.* GROUP BY repo HAVING count(*) > 1;
