ATTACH MCP SERVER gh URL 'https://mcp.example/github'

ATTACH MCP SERVER gh URL 'https://mcp.example/github' LISTEN pull_request.opened (repo = 'a/b'), "clock-tick" ("everyNth" = 5)

ATTACH MCP SERVER gh URL 'https://mcp.example/github' LISTEN "clock-tick"

SELECT number, title FROM gh.pull_request.opened

SELECT * FROM gh.*

SELECT * FROM system.mcp_servers WHERE server = 'gh'

SELECT status FROM system.mcp_servers, log

CREATE EVENT gh.mine VERSION 1 (n INT)

INSERT INTO gh.pull_request.opened (number) VALUES (1)

ALTER EVENT gh.pull_request.opened ADD VERSION 2 (number BIGINT)

DROP EVENT gh."clock-tick"

ALTER MCP SERVER gh REFRESH

ALTER MCP SERVER hg REFRESH

ALTER MCP SERVER gh TOKEN 'never-shown'

ALTER MCP SERVER hg TOKEN 'never-shown'

ALTER MCP SERVER gh TOKEN

ALTER MCP SERVER gh TOKEN never-shown

ALTER MCP SERVER gh TOKEN "never-shown"

ALTER MCP SERVER gh TOKEN 'never' 'shown'

ALTER MCP SERVER gh TOKEN 'never shown'

ALTER MCP SERVER gh TOKEN ''

ALTER MCP SERVER gh AUTO REFRESH ON

ALTER MCP SERVER hg AUTO REFRESH ON

ALTER MCP SERVER gh AUTO REFRESH

ALTER MCP SERVER gh TOKEN 'never-shown' LISTEN "clock-tick"

ALTER MCP SERVER gh URL 'https://mcp.example/other'

ATTACH MCP SERVER two URL 'https://mcp.example/github' LISTEN "clock-tock"

ATTACH MCP SERVER two URL 'https://mcp.example/github' LISTEN "clock-tick" (every = 5)

ATTACH MCP SERVER two URL 'https://mcp.example/github' LISTEN "clock-tick" (label = 'a', label = 'b')

ATTACH MCP SERVER two URL 'https://mcp.example/github' LISTEN "clock-tick", "clock-tick"

ATTACH MCP SERVER two URL 'https://mcp.example/unnameable'

ATTACH MCP SERVER system URL 'https://mcp.example/github'

ATTACH MCP SERVER a.b URL 'https://mcp.example/github'

ATTACH MCP SERVER two

CREATE MCP SERVER two URL 'https://mcp.example/github'

DROP MCP SERVER gh

DETACH MCP SERVER gh

DETACH MCP SERVER gh

DROP EVENT gh."clock-tick"

ATTACH MCP SERVER gh URL 'https://mcp.example/github' LISTEN "clock-tick"
