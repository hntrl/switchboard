"""One sandbox for each thread.

Its proxy adds the GitHub token to a clone or fetch of a listed repo, and to nothing else. So the
token is never in the sandbox, and a push has none.
"""

from typing import Any

from managed_deepagents import basic, connections, define_sandbox

from repos import listed_repos


def proxy_rules(repos: list[str]) -> list[dict[str, Any]]:
    if not repos:
        return []
    # A path is all that a rule can tell requests apart by. `info/refs` is also how a push starts,
    # but only lists the branches. What changes them is `git-receive-pack`.
    paths = [
        f"/{repo}{suffix}/{service}"
        for repo in repos
        for suffix in ("", ".git")
        for service in ("info/refs", "git-upload-pack")
    ]
    token = basic("x-access-token", connections.get("worker-agent-github", {"type": "agent"}))
    return [
        {
            "name": "github-fetch",
            "match_hosts": ["github.com"],
            "match_paths": paths,
            "headers": [{"name": "Authorization", "value": token}],
        }
    ]


sandbox = define_sandbox(
    default_timeout=900,
    idle_ttl_seconds=1800,
    proxy_config={"rules": proxy_rules(listed_repos())},
)
