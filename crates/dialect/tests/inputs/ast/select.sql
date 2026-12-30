SELECT *, (data->>'number')::INT AS number
FROM github.*, agent.a.b@1
WHERE a = 1 OR NOT b AND c <> -2 + 3 * 4
ORDER BY number DESC NULLS LAST, _position
LIMIT 10;

SELECT DISTINCT a || 'x' || (b || c) AS d, trim(a), substring(a FROM 2), round(n)
FROM github.*
WHERE a NOT BETWEEN 1 + 1 AND 2 AND b ILIKE 'x%' OR NOT c LIKE d
GROUP BY a
HAVING count(*) > 1
ORDER BY d
LIMIT 10 OFFSET 20;
