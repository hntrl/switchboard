"""Reading GitHub, and the one thing the agent can change there: a new branch, in a draft.

Both happen here, outside the sandbox, so the token stays out of it. The token may be able to do
more, and these tools are what limits it.
"""

import asyncio
import os
import re
import shlex
from collections.abc import Iterator
from io import BytesIO
from typing import Any, Literal
from uuid import uuid4

import httpx
from deepagents.backends.protocol import SandboxBackendProtocol
from dulwich.client import HttpGitClient
from dulwich.object_format import DEFAULT_OBJECT_FORMAT
from dulwich.objects import ObjectID
from dulwich.pack import PackData, PackInflater, UnpackedObject, full_unpacked_object
from dulwich.refs import Ref
from langchain.tools import tool
from langchain_core.tools import ToolException
from managed_deepagents import ManagedToolRuntime, connections

from repos import is_listed, listed_repos, may_read
from tools.switchboard import Context

API = "https://api.github.com"
GITHUB = "https://github.com"
BRANCH = re.compile(r"agent/[a-z0-9]+(?:[.-][a-z0-9]+)*")
ORIGIN = re.compile(r"https://github\.com/([\w.-]+)/([\w.-]+?)(?:\.git)?/?")
ACCEPT = {
    "json": "application/vnd.github+json",
    "diff": "application/vnd.github.diff",
    "raw": "application/vnd.github.raw+json",
}
MOST_BYTES = 10_000_000
MOST_CHARACTERS = 40_000


@tool
async def read_github(
    path: str, format: Literal["json", "diff", "raw"] = "json", start: int = 0
) -> str:
    """Sends a GET to GitHub's REST API, and returns what it says.

    `path` starts with `/repos/<owner>/<repo>`, and can have a query: `/repos/a/b/pulls?state=all`.
    `diff` is for a pull request, a commit or a comparison, and `raw` for a file in `contents`. A
    long answer is cut, and says which `start` gives the rest.
    """
    if not may_read(path):
        repos = ", ".join(listed_repos()) or "none"
        raise ToolException(
            f"the path has to be /rate_limit or in /repos/<owner>/<repo>, with nothing encoded in "
            f"it. The repos you can read: {repos}"
        )
    headers = {"Authorization": f"Bearer {await _token()}", "Accept": ACCEPT[format]}
    async with httpx.AsyncClient(timeout=30) as http:
        response, body = await _get(http, f"{API}{path}", headers)
        if response.has_redirect_location:
            # Logs and archives are on another host, whose address is all it takes to read them.
            location = response.headers["Location"]
            if (
                not location.startswith("https://")
                or httpx.URL(location).host == httpx.URL(API).host
            ):
                raise ToolException("that has moved to a path that you can't read")
            response, body = await _get(http, location, {})
    if not response.is_success:
        raise ToolException(
            f"GitHub said {response.status_code}: {body[:300].decode(errors='replace')}"
        )
    if b"\0" in body:
        raise ToolException("that isn't text. A job's log is, and so are most files in a clone")

    text = body.decode(errors="replace")
    end = start + MOST_CHARACTERS
    notes = []
    if end < len(text):
        notes.append(f"[Cut at {end} of {len(text)} characters. Go on with start={end}]")
    if len(body) >= MOST_BYTES:
        notes.append(f"[GitHub has more than the {MOST_BYTES} bytes that this can read]")
    if following := response.links.get("next"):
        # GitHub's link names the repo by its number, which isn't a path that can be read.
        query = httpx.URL(following["url"]).query.decode()
        notes.append(f"[Next page: {path.partition('?')[0]}?{query}]")
    return "\n".join([text[start:end], *notes])


async def _get(
    http: httpx.AsyncClient, url: str, headers: dict[str, str]
) -> tuple[httpx.Response, bytes]:
    body = b""
    async with http.stream("GET", url, headers=headers, follow_redirects=False) as response:
        async for chunk in response.aiter_bytes():
            body += chunk
            if len(body) >= MOST_BYTES:
                break
    return response, body[:MOST_BYTES]


async def _token() -> str:
    token: str = await connections.get("worker-agent-github", {"type": "agent"})
    return token


@tool
async def open_pull_request(
    path: str, title: str, body: str, runtime: ManagedToolRuntime[Context], base: str | None = None
) -> str:
    """Pushes the branch that's checked out at `path`, and opens a draft pull request from it.

    Commit first, on a new branch named `agent/<what-it-does>`: lowercase words joined by hyphens.
    It can't be pushed again, so finish the work before. It merges into `base`, or the repo's
    default branch.
    """
    _require_writes(runtime)
    if not runtime.backend:
        raise ToolException("this run has no sandbox to push from")
    checkout = Checkout(runtime.backend, path)
    branch = await checkout.git("rev-parse --abbrev-ref HEAD")
    if not BRANCH.fullmatch(branch):
        raise ToolException(f"the branch has to be named agent/<what-it-does>, not {branch}")
    origin = ORIGIN.fullmatch(await checkout.git("config remote.origin.url"))
    if not origin:
        raise ToolException("its origin isn't an https URL of a repo on GitHub")
    if await checkout.git("status --porcelain | wc -l") != "0":
        raise ToolException("commit or discard the changes first")
    owner, repo = origin.groups()
    if not is_listed(f"{owner}/{repo}"):
        raise ToolException(f"{owner}/{repo} isn't one of the repos you work with")

    token = await _token()
    headers = {"Authorization": f"Bearer {token}", "Accept": ACCEPT["json"]}
    api = f"{API}/repos/{owner}/{repo}"
    async with httpx.AsyncClient(headers=headers, timeout=30) as github:
        base = base or _json(await github.get(api))["default_branch"]
        await checkout.git(f"fetch --quiet origin {shlex.quote(f'refs/heads/{base}')}")
        commits = (await checkout.git("rev-list FETCH_HEAD..HEAD")).split()
        if not commits:
            raise ToolException(f"{branch} has no commits that {base} doesn't have")
        pack = await checkout.pack("FETCH_HEAD")
        await asyncio.to_thread(_push, f"/{owner}/{repo}.git", branch, commits[0], pack, token)

        new = {"title": title, "body": body, "head": branch, "base": base, "draft": True}
        return f"Opened {_json(await github.post(f'{api}/pulls', json=new))['html_url']}"


def _require_writes(runtime: ManagedToolRuntime[Context]) -> None:
    owner = os.environ.get("GITHUB_WRITES_FOR")
    if not owner:
        raise ToolException("opening pull requests isn't switched on, so GitHub is read-only")
    # Everyone in the LangSmith workspace can start a run, and the token is one person's.
    principal = getattr(runtime.server_info, "principal", None)
    if not principal or principal.id != f"langsmith:user:{owner}":
        raise ToolException("this run wasn't started with the API key of the person who allowed it")


class Checkout:
    """A repo in the sandbox."""

    def __init__(self, sandbox: SandboxBackendProtocol, path: str) -> None:
        self.sandbox = sandbox
        self.path = path

    async def git(self, args: str) -> str:
        return await self._run(f"git {args}")

    async def pack(self, base: str) -> bytes:
        """The objects that HEAD has and `base` doesn't."""
        file = f"/tmp/{uuid4().hex}.pack"
        revisions = f"printf 'HEAD\\n^{base}\\n'"
        await self._run(f"{revisions} | git pack-objects --quiet --revs --stdout > {file}")
        try:
            [download] = await self.sandbox.adownload_files([file])
        finally:
            await self._run(f"rm {file}")
        if not download.content:
            raise ToolException(f"couldn't read the commits: {download.error}")
        return download.content

    async def _run(self, command: str) -> str:
        done = await self.sandbox.aexecute(f"cd {shlex.quote(self.path)} && {command}")
        if done.exit_code != 0:
            raise ToolException(done.output)
        return done.output.strip()


def _push(repo: str, branch: str, commit: str, pack: bytes, token: str) -> None:
    ref = Ref(f"refs/heads/{branch}".encode())

    def update(refs: dict[Ref, ObjectID]) -> dict[Ref, ObjectID]:
        if ref in refs:
            raise ToolException(f"{branch} is on GitHub already: name another branch")
        return {ref: ObjectID(commit.encode())}

    def objects(*_: object, **__: object) -> tuple[int, Iterator[UnpackedObject]]:
        data = PackData.from_file(BytesIO(pack), DEFAULT_OBJECT_FORMAT, len(pack))
        return len(data), map(full_unpacked_object, PackInflater.for_pack_data(data))

    git = HttpGitClient(GITHUB, username="x-access-token", password=token)
    result = git.send_pack(repo, update, objects)
    for name, error in (result.ref_status or {}).items():
        if error:
            raise ToolException(f"GitHub refused {name.decode()}: {error}")


def _json(response: httpx.Response) -> Any:
    if response.is_error:
        raise ToolException(f"GitHub said {response.status_code}: {response.text[:300]}")
    return response.json()
