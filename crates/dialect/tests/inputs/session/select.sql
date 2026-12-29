CREATE EVENT github.pr.opened VERSION 1 (repo TEXT, number INT, title TEXT, open BOOLEAN, at TIMESTAMPTZ, body JSONB, tags TEXT[]);
CREATE EVENT github.pr.closed VERSION 1 (repo TEXT, number BIGINT, reason TEXT);

SELECT * FROM log

SELECT _position, _event, data->>'repo' AS repo FROM log WHERE _event = 'github.pr.opened' AND _position > 100 LIMIT 20

SELECT repo, data->'title' AS title FROM github.*

SELECT repo, data FROM github.pr.opened, github.pr.closed

SELECT number FROM github.*

SELECT p.repo FROM github.pr.opened AS p WHERE p.number IN (1, 2) ORDER BY p.at DESC

SELECT CASE WHEN open THEN 'open' ELSE 'closed' END AS state, coalesce(title, repo) AS label, number * 1.5 AS more FROM github.pr.opened

SELECT _id FROM log WHERE 'e1' = ANY(_in_response_to)

SELECT repo FROM github.pr.opened WHERE at > '2026-01-01'

SELECT data FROM github.pr.opened

SELECT title FROM github.pr.opened, log

SELECT repo FROM gitlab.*

SELECT repo FROM github.pr.opend

SELECT repos FROM github.pr.opened

SELECT x.repo FROM github.pr.opened

SELECT number + 1 FROM github.pr.opened

SELECT repo, title AS repo FROM github.pr.opened

SELECT repo FROM github.pr.opened WHERE number = '5'

SELECT repo FROM github.pr.opened WHERE title = NULL

SELECT repo FROM github.pr.opened WHERE title

SELECT _id FROM log WHERE data->>'number' = 5

SELECT _id FROM log WHERE data->'number' > 5

SELECT data->>'number'::INT AS number FROM log

SELECT _id FROM log WHERE data->'severity' = 'high'

SELECT repo FROM github.pr.opened WHERE number BETWEEN 1 AND 2

SELECT repo FROM github.pr.opened WHERE title LIKE '%fix%'

SELECT repo FROM github.pr.opened WHERE at > now()

SELECT repo FROM github.pr.opened WHERE number IN (SELECT 1)

SELECT count(*) AS n FROM log

SELECT repo FROM github.pr.opened GROUP BY repo

SELECT repo FROM github.pr.opened JOIN github.pr.closed ON true

SELECT repo FROM github.pr.opened AS OF POSITION 5

SELECT * FROM log LIMIT 10 OFFSET 5

SELECT * FROM log ORDER BY 1

SELECT * FROM log ORDER BY data

SELECT * FROM log ORDER BY _position USING <

SELECT * FROM log ORDER BY _position NULLS BIG

SELECT * FROM log ORDER BY _position LIMIT 5 WHERE _position > 1

SELECT 1

SELECT DISTINCT repo FROM github.*

WITH x AS (SELECT 1) SELECT * FROM x
