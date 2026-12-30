-- The bridge. Its events are some of what routes.sql subscribes to.
ATTACH MCP SERVER github URL '${BRIDGE_URL}/github';
