ATTACH MCP SERVER github URL 'https://mcp.github.com';

ATTACH MCP SERVER everything URL 'http://localhost:3001/mcp'
  LISTEN "clock-tick" ("everyNth" = 5, label = 'x'), incident.resolved;

ALTER MCP SERVER github REFRESH;

DETACH MCP SERVER github;
