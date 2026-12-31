"""What the sandbox is given."""

from collections.abc import Iterator
from typing import Any

import pytest
from langsmith import utils

from sandbox import git_author, langsmith_rule


@pytest.fixture(autouse=True)
def forget() -> Iterator[None]:
    """LangSmith's settings are remembered, so a test has to start and end without them."""
    remembered: tuple[Any, ...] = (utils.get_env_var, utils.get_tracer_project)
    for function in remembered:
        function.cache_clear()
    yield
    for function in remembered:
        function.cache_clear()


@pytest.mark.parametrize(
    ("endpoint", "host"),
    [
        (None, "api.smith.langchain.com"),
        ("https://eu.api.smith.langchain.com/", "eu.api.smith.langchain.com"),
        ("https://langsmith.example.com:8443/api/v1", "langsmith.example.com"),
    ],
)
def test_only_langsmith_gets_the_key(
    endpoint: str | None, host: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("LANGSMITH_ENDPOINT", raising=False)
    if endpoint:
        monkeypatch.setenv("LANGSMITH_ENDPOINT", endpoint)
    monkeypatch.setenv("LANGSMITH_API_KEY", "the deployment's")
    monkeypatch.setenv("HOSTED_LANGSERVE_PROJECT_NAME", "worker-agent-1")
    rule = langsmith_rule()
    assert rule["match_hosts"] == [host]
    [header] = rule["headers"]
    assert header["name"] == "X-Api-Key" and header["value"].slug == "worker-agent-langsmith"
    assert rule["env_vars"] == {
        "LANGSMITH_ENDPOINT": (endpoint or "https://api.smith.langchain.com").rstrip("/"),
        "LANGSMITH_PROJECT": "worker-agent-1",
        "LANGSMITH_API_KEY": "placeholder",
    }


def test_who_commits_can_be_set(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GIT_NAME", "Ada")
    monkeypatch.setenv("GIT_EMAIL", "")
    author = git_author()
    assert author["GIT_AUTHOR_NAME"] == author["GIT_COMMITTER_NAME"] == "Ada"
    assert author["GIT_AUTHOR_EMAIL"] == author["GIT_COMMITTER_EMAIL"] == "worker-agent@localhost"
