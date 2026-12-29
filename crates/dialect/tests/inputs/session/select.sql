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

SELECT DISTINCT repo AS r FROM github.* WHERE repo <> 'a' ORDER BY r DESC LIMIT 5 OFFSET 5

SELECT DISTINCT repo FROM github.* ORDER BY _position

SELECT DISTINCT repo, data FROM github.*

SELECT DISTINCT ON (repo) repo, number FROM github.pr.opened

SELECT DISTINCT * FROM system.events

SELECT repo, count(*) AS n FROM github.* GROUP BY repo HAVING count(*) > 1 AND repo LIKE 'a%'

SELECT DISTINCT count(*) AS n FROM github.* GROUP BY repo ORDER BY n

SELECT repo FROM github.* GROUP BY repo HAVING _position > 1

SELECT repo FROM github.* GROUP BY repo HAVING count(*)

SELECT repo FROM github.* HAVING count(*) > 1 WHERE repo = 'a'

SELECT repo FROM github.pr.opened WHERE at NOT BETWEEN '2026-01-01' AND '2026-02-01'

SELECT repo FROM github.pr.opened WHERE body BETWEEN '1' AND '2'

SELECT repo FROM github.pr.opened WHERE title NOT ILIKE repo || '%'

SELECT repo FROM github.pr.opened WHERE number LIKE '1%'

SELECT repo FROM github.pr.opened WHERE title LIKE '100\'

SELECT repo FROM github.pr.opened WHERE title LIKE 'a!%' ESCAPE '!'

SELECT repo FROM github.pr.opened WHERE title LIKE ANY(tags)

SELECT repo || '#' || number || ' ' || open AS label FROM github.pr.opened

SELECT number || number AS x FROM github.pr.opened

SELECT repo || body AS x FROM github.pr.opened

SELECT repo || at AS x FROM github.pr.opened

SELECT nullif(title, '') AS a, greatest(number, 1.5) AS b, least(at, '2026-01-01') AS c, lower(title) AS d, upper(title) AS e, length(title) AS f, trim(title) AS g FROM github.pr.opened

SELECT substring(title, 2) AS a, substring(title FROM 2 FOR 3) AS b, round(number / 2.0) AS c, round(number) AS d FROM github.pr.opened

SELECT greatest(body, body) AS x FROM github.pr.opened

SELECT round(title) AS x FROM github.pr.opened

SELECT lower(number) AS x FROM github.pr.opened

SELECT round(number * 1.5, 2) AS x FROM github.pr.opened

SELECT nullif(title) AS x FROM github.pr.opened

SELECT trim(BOTH 'x' FROM title) AS x FROM github.pr.opened

SELECT substring(title FOR 2) AS x FROM github.pr.opened

SELECT floor(number) AS x FROM github.pr.opened

SELECT row_number() OVER (ORDER BY _position) AS n FROM log

SELECT random() AS x FROM log

SELECT repo FROM github.pr.opened UNION SELECT repo FROM github.pr.closed

SELECT o.repo, c.reason FROM github.pr.opened o, github.pr.closed c WHERE o.repo = c.repo AND o.number = c.number AND c.reason <> 'x'

SELECT * FROM github.pr.opened, github.pr.closed WHERE opened.repo = closed.repo

SELECT repo FROM github.pr.opened, github.pr.closed WHERE github.pr.opened.repo = github.pr.closed.repo ORDER BY opened.at LIMIT 3

SELECT o.repo FROM github.pr.opened o, github.pr.closed

SELECT o.repo FROM github.pr.opened o, github.pr.closed c, log l WHERE o.repo = c.repo

SELECT e.repo FROM github.pr.opened, github.pr.closed AS e WHERE e.repo = 'a'

SELECT x.repo FROM github.pr.opened, github.pr.closed

SELECT a.b.repo FROM github.pr.opened

WITH x AS (SELECT 1) SELECT * FROM x
