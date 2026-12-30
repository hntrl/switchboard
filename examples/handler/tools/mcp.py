"""What the agent can read besides its sandbox. Add yours here, with a connection for its token."""

from managed_deepagents import connections, define_mcp

mcp = define_mcp(
    servers={
        "github": {
            "transport": "http",
            "url": "https://api.githubcopilot.com/mcp/readonly",
            "connection": connections.get("handler-github", {"type": "agent"}),
        }
    }
)
