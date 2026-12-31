"""What the agent can read from GitHub, and what gets the token."""

from collections.abc import Callable
from functools import partial

import httpx
import pytest
from langchain_core.tools import ToolException

from repos import may_read
from sandbox import github_rules
from tools.github import MOST_CHARACTERS, read_github

APP = "/repos/acme/app"
NEXT = '<https://api.github.com/repositories/7/pulls?state=all&page=2>; rel="next"'


@pytest.fixture(autouse=True)
def listed(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GITHUB_REPOS", "Acme/app, acme/site")


@pytest.mark.parametrize(
    "path",
    [
        APP,
        "/repos/ACME/App/pulls?state=all&per_page=100",
        "/repos/acme/site/issues/1/comments",
        f"{APP}/contents/src/main.py?ref=agent/fix%20it",
        f"{APP}/compare/main...agent/fix-it",
        f"{APP}/actions/jobs/1/logs",
        "/rate_limit",
    ],
)
def test_it_reads_the_repos_that_are_listed(path: str, monkeypatch: pytest.MonkeyPatch) -> None:
    assert may_read(path)
    monkeypatch.setenv("GITHUB_REPOS", " , ")
    assert not may_read(path)


@pytest.mark.parametrize(
    "path",
    [
        # What reaches other repos.
        "/graphql",
        "/search/code?q=repo:acme/app",
        "/repositories/1",
        "/user/repos",
        "/repos/acme/secret",
        "/repos/acme/app2/pulls",
        "/repos/acme",
        f"{APP}/compare/main...acme:secret:main",
        "/rate_limit/x",
        # Paths that aren't what they seem.
        f"{APP}/../secret",
        f"{APP}/./pulls",
        f"{APP}/%2e%2e/secret",
        "/repos/acme%2Fapp",
        f"{APP}/",
        f"/{APP}",
        f"{APP}\\..\\secret",
        f"{APP}\n",
        f"{APP}#x",
        f"{APP}?a=b c",
        "",
        # Other hosts.
        "@example.com/repos/acme/app",
        ".example.com/repos/acme/app",
        "https://api.github.com/repos/acme/app",
    ],
)
async def test_it_reads_nothing_else(path: str) -> None:
    with pytest.raises(ToolException, match="Acme/app, acme/site"):
        await read_github.ainvoke({"path": path})


@pytest.fixture
def github(monkeypatch: pytest.MonkeyPatch) -> Callable[..., list[httpx.Request]]:
    def answers(*responses: httpx.Response) -> list[httpx.Request]:
        asked: list[httpx.Request] = []
        left = iter(responses)

        def answer(request: httpx.Request) -> httpx.Response:
            asked.append(request)
            return next(left)

        client = partial(httpx.AsyncClient, transport=httpx.MockTransport(answer))
        monkeypatch.setattr(httpx, "AsyncClient", client)
        return asked

    return answers


async def test_it_says_where_the_rest_is(github: Callable[..., list[httpx.Request]]) -> None:
    text = "a" * MOST_CHARACTERS + "b"
    asked = github(*(httpx.Response(200, text=text, headers={"Link": NEXT}) for _ in range(2)))
    first = await read_github.ainvoke({"path": f"{APP}/pulls?state=all"})
    assert "b" not in first.split("\n")[0] and f"start={MOST_CHARACTERS}]" in first
    assert first.endswith(f"[Next page: {APP}/pulls?state=all&page=2]")
    rest = await read_github.ainvoke({"path": f"{APP}/pulls", "start": MOST_CHARACTERS})
    assert rest.split("\n")[0] == "b" and "Cut" not in rest
    assert {request.method for request in asked} == {"GET"}
    assert asked[0].url == f"https://api.github.com{APP}/pulls?state=all"
    assert asked[0].headers["authorization"] == "Bearer token of worker-agent-github"


async def test_another_host_doesnt_get_the_token(
    github: Callable[..., list[httpx.Request]],
) -> None:
    logs = "https://logs.example.com/1?signature=x"
    asked = github(httpx.Response(302, headers={"Location": logs}), httpx.Response(200, text="ok"))
    assert await read_github.ainvoke({"path": f"{APP}/actions/jobs/1/logs"}) == "ok"
    assert asked[1].url == logs and "authorization" not in asked[1].headers


@pytest.mark.parametrize(
    "location", ["https://api.github.com/repositories/7", "/repositories/7", "http://example.com/"]
)
async def test_it_doesnt_follow_a_repo_that_moved(
    location: str, github: Callable[..., list[httpx.Request]]
) -> None:
    asked = github(httpx.Response(301, headers={"Location": location}))
    with pytest.raises(ToolException, match="moved"):
        await read_github.ainvoke({"path": APP})
    assert len(asked) == 1


def test_only_a_fetch_gets_the_token_in_the_sandbox() -> None:
    assert github_rules([]) == []
    [rule] = github_rules(["acme/app"])
    assert rule["match_hosts"] == ["github.com"]
    # Without a wildcard, a path matches only itself.
    assert rule["match_paths"] == [
        "/acme/app/info/refs",
        "/acme/app/git-upload-pack",
        "/acme/app.git/info/refs",
        "/acme/app.git/git-upload-pack",
    ]
