ATTACH MCP SERVER github URL 'https://mcp.github.com';

ATTACH MCP SERVER everything URL 'http://localhost:3001/mcp'
  LISTEN "clock-tick" ("everyNth" = 5, label = 'x'), incident.resolved;

ALTER MCP SERVER github REFRESH;

DETACH MCP SERVER github;

ATTACH MCP SERVER github URL 'https://mcp.github.com' LISTEN "clock-tick" TOKEN 'never-shown';

ALTER MCP SERVER github TOKEN 'never-shown';

ATTACH MCP SERVER github URL 'https://mcp.github.com' TOKEN 'never-shown' AUTO REFRESH ON;

ATTACH MCP SERVER github URL 'https://mcp.github.com' AUTO REFRESH OFF;

ALTER MCP SERVER github AUTO REFRESH OFF;
