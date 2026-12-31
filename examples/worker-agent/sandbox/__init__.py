"""One sandbox for each thread.

Its proxy adds the GitHub token to a clone or fetch of a listed repo, and a LangSmith key to
requests to LangSmith's API. So neither is ever in the sandbox, and a push has no token.
"""

import os
from typing import Any
from urllib.parse import urlsplit

from langsmith.utils import get_api_url, get_tracer_project
from managed_deepagents import basic, connections, define_sandbox

from repos import listed_repos


def github_rules(repos: list[str]) -> list[dict[str, Any]]:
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


def langsmith_rule() -> dict[str, Any]:
    # A key of its own, for reading. The deployment's can also run commands in the workspace's
    # sandboxes, and Switchboard's may be one of them.
    key = connections.get("worker-agent-langsmith", {"type": "agent"})
    endpoint = get_api_url(None)
    return {
        "name": "langsmith",
        "match_hosts": [urlsplit(endpoint).hostname],
        "headers": [{"name": "X-Api-Key", "value": key}],
        "env_vars": {
            "LANGSMITH_ENDPOINT": endpoint,
            "LANGSMITH_PROJECT": get_tracer_project() or "default",
            # The CLI doesn't start without one, and the proxy puts the real one in its place.
            "LANGSMITH_API_KEY": "placeholder",
        },
    }


def git_author() -> dict[str, str]:
    name = os.environ.get("GIT_NAME") or "worker-agent"
    email = os.environ.get("GIT_EMAIL") or "worker-agent@localhost"
    return {
        "GIT_AUTHOR_NAME": name,
        "GIT_AUTHOR_EMAIL": email,
        "GIT_COMMITTER_NAME": name,
        "GIT_COMMITTER_EMAIL": email,
    }


sandbox = define_sandbox(
    default_timeout=900,
    idle_ttl_seconds=1800,
    run_config={"env_vars": git_author()},
    proxy_config={"rules": [*github_rules(listed_repos()), langsmith_rule()]},
)
