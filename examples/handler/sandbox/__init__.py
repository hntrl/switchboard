"""One sandbox for each thread.

Its proxy adds each token to the requests that need it, so no token is ever in the sandbox.
"""

import os
from urllib.parse import urlsplit

from managed_deepagents import basic, bearer, connections, define_sandbox

github = connections.get("handler-github", {"type": "agent"})
slack = connections.get("handler-slack", {"type": "agent"})
switchboard = connections.get("handler-switchboard", {"type": "agent"})

# `mda build` runs without the setting.
switchboard_url = os.environ.get("SWITCHBOARD_URL") or "https://switchboard.invalid"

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
            {
                "name": "slack",
                "match_hosts": ["slack.com"],
                "headers": [{"name": "Authorization", "value": bearer(slack)}],
            },
            {
                "name": "switchboard",
                "match_hosts": [urlsplit(switchboard_url).hostname or ""],
                "headers": [{"name": "Authorization", "value": bearer(switchboard)}],
            },
        ]
    },
)
