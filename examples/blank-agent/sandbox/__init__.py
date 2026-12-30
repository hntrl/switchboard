"""One sandbox for each thread.

Its proxy adds the token to requests to GitHub, so the token is never in the sandbox. It's the one
that only reads: see tools/github.py for the other.
"""

from managed_deepagents import basic, bearer, connections, define_sandbox

github = connections.get("blank-agent-github", {"type": "agent"})

sandbox = define_sandbox(
    default_timeout=900,
    idle_ttl_seconds=1800,
    proxy_config={
        "rules": [
            {
                "name": "github-api",
                "match_hosts": ["api.github.com", "uploads.github.com"],
                "headers": [{"name": "Authorization", "value": bearer(github)}],
            },
            {
                "name": "github-git",
                "match_hosts": ["github.com"],
                "headers": [{"name": "Authorization", "value": basic("x-access-token", github)}],
            },
        ]
    },
)
