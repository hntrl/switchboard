"""The GitHub repos the agent may work with, and what it may read from GitHub's API."""

import os
import re

# Nothing that's encoded, so a path here and a path at GitHub are the same. No colon either, since
# `compare/main...someone:branch` reads another repo.
PATH = re.compile(r"/([\w.@+~,=/-]+)(?:\?[!-\"$-~]*)?", re.ASCII)


def listed_repos() -> list[str]:
    return [repo.strip() for repo in os.environ.get("GITHUB_REPOS", "").split(",") if repo.strip()]


def is_listed(repo: str) -> bool:
    return repo.lower() in {listed.lower() for listed in listed_repos()}


def may_read(path: str) -> bool:
    """Whether this path of the API is about a listed repo. Search and GraphQL reach others."""
    match = PATH.fullmatch(path)
    if not match or not listed_repos():
        return False
    parts = match[1].split("/")
    if {"", ".", ".."}.intersection(parts):
        return False
    return parts == ["rate_limit"] or (parts[0] == "repos" and is_listed("/".join(parts[1:3])))
