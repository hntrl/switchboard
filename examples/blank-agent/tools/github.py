"""The one thing the agent can change on GitHub: a branch of its own, in a draft pull request.

The token that can do that is used here, outside the sandbox. A shell command never has it.
"""

import asyncio
import os
import re
import shlex
from collections.abc import Iterator
from io import BytesIO
from typing import Any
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

from tools.switchboard import Context

API = "https://api.github.com"
GITHUB = "https://github.com"
BRANCH = re.compile(r"agent/[a-z0-9]+(?:[.-][a-z0-9]+)*")
ORIGIN = re.compile(r"https://github\.com/([\w.-]+)/([\w.-]+?)(?:\.git)?/?")


@tool
async def open_pull_request(
    path: str, title: str, body: str, runtime: ManagedToolRuntime[Context], base: str | None = None
) -> str:
    """Pushes the branch that's checked out at `path`, and opens a draft pull request from it.

    Commit first, on a branch named `agent/<what-it-does>`: lowercase words joined by hyphens. If
    the branch has a pull request already, that one gets the new commits. It merges into `base`, or
    the repo's default branch.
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

    token = await connections.get("blank-agent-github-write", {"type": "agent"})
    headers = {"Authorization": f"Bearer {token}", "Accept": "application/vnd.github+json"}
    api = f"{API}/repos/{owner}/{repo}"
    async with httpx.AsyncClient(headers=headers, timeout=30) as github:
        base = base or _json(await github.get(api))["default_branch"]
        await checkout.git(f"fetch --quiet origin {shlex.quote(f'refs/heads/{base}')}")
        commits = (await checkout.git("rev-list FETCH_HEAD..HEAD")).split()
        if not commits:
            raise ToolException(f"{branch} has no commits that {base} doesn't have")
        pack = await checkout.pack("FETCH_HEAD")
        await asyncio.to_thread(_push, f"/{owner}/{repo}.git", branch, commits, pack, token)

        head = {"head": f"{owner}:{branch}", "state": "open"}
        for pull in _json(await github.get(f"{api}/pulls", params=head)):
            return f"Pushed to {pull['html_url']}"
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


def _push(repo: str, branch: str, commits: list[str], pack: bytes, token: str) -> None:
    ref = Ref(f"refs/heads/{branch}".encode())

    def update(refs: dict[Ref, ObjectID]) -> dict[Ref, ObjectID]:
        if ref in refs and refs[ref].decode() not in commits:
            raise ToolException(f"{branch} has commits on GitHub that aren't here: pull them first")
        return {ref: ObjectID(commits[0].encode())}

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
