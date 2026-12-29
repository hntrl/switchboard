SELECT *, (data->>'number')::INT AS number
FROM github.*, agent.a.b@1
WHERE a = 1 OR NOT b AND c <> -2 + 3 * 4
ORDER BY number DESC NULLS LAST, _position
LIMIT 10;
