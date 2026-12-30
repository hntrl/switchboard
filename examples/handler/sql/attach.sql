-- The bridge's two servers. Their events are what routes.sql subscribes to.
ATTACH MCP SERVER slack URL '${BRIDGE_URL}/slack';
ATTACH MCP SERVER github URL '${BRIDGE_URL}/github';
