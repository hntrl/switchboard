"""What happens on the pull requests that involve the token's owner, by polling GitHub's REST API.

Everything has an id from GitHub, so looking twice is harmless, and each look overlaps the last.
"""

import asyncio
import logging
import time
from collections.abc import AsyncIterator, Iterable
from datetime import UTC, datetime, timedelta
from typing import Any, Self

import httpx

from .events import EventType
from .journal import Event, Journal

logger = logging.getLogger(__name__)

PULL_REQUEST = {
    "repo": "string",
    "number": "integer",
    "title": "string",
    "url": "string",
    "author": "string",
}
# GitHub's search can lag, so each look goes this far back over the last one.
OVERLAP = timedelta(minutes=15)
# Checks don't count as an update, so an open pull request's are looked at for this long after one.
CHECKS = timedelta(days=3)
# How long it can fail before it's a problem worth reporting.
PATIENCE = timedelta(minutes=5)
PAGE = 100
MAX_BODY = 4000
FINE = ("success", "neutral", "skipped")


def _type(name: str, description: str, *fields: str) -> EventType:
    return EventType(
        f"pull_request.{name}", description, {**PULL_REQUEST, **dict.fromkeys(fields, "string")}
    )


class GitHub:
    name = "github"
    events = (
        _type(
            "review_requested",
            "Someone's review was requested. A team's name has its organization: acme/core.",
            *("sender", "reviewer"),
        ),
        _type(
            "reviewed",
            "A review was submitted. Its inline comments aren't here.",
            *("sender", "state", "body"),
        ),
        _type("commented", "Someone commented in the conversation.", "sender", "body"),
        _type(
            "checks_completed",
            "Every check run so far on the latest commit finished. More may still start.",
            *("sha", "conclusion", "failed"),
        ),
        _type("merged", "It was merged.", "sender"),
        _type("closed", "It was closed without being merged.", "sender"),
    )

    def __init__(
        self,
        journal: Journal,
        token: str,
        api: str = "https://api.github.com",
        every: float = 60,
    ) -> None:
        self._journal = journal
        self._every = every
        self._http = httpx.AsyncClient(
            base_url=api,
            headers={
                "Accept": "application/vnd.github+json",
                "Authorization": f"Bearer {token}",
                "X-GitHub-Api-Version": "2022-11-28",
            },
            timeout=30,
        )
        # Answers to ask about again by their ETag, which is free when they haven't changed.
        self._answers: dict[str, httpx.Response] = {}
        self._last_answers: dict[str, httpx.Response] = {}
        self._looked = _now()
        self._problem: str | None = None
        self._looking: asyncio.Task[None] | None = None

    async def __aenter__(self) -> Self:
        """Looks again and again."""
        self._looking = asyncio.create_task(self._run())
        return self

    async def __aexit__(self, *_: object) -> None:
        if self._looking:
            self._looking.cancel()
            await asyncio.wait([self._looking])
        await self._http.aclose()

    async def problem(self) -> str | None:
        return self._problem if _now() - self._looked > PATIENCE else None

    async def _run(self) -> None:
        while True:
            wait = self._every
            try:
                await self.look()
                self._looked, self._problem = _now(), None
            except Exception as error:
                self._problem = f"can't read GitHub: {error}"
                logger.warning(self._problem)
                if isinstance(error, httpx.HTTPStatusError):
                    wait = max(wait, _limited_for(error.response))
            await asyncio.sleep(wait)

    async def look(self) -> None:
        """One look at everything since the last that finished. The first starts from now."""
        now = _now()
        started = self._time("started") or now
        last = self._time("looked") or now
        self._keep_time("started", started)
        self._keep_time("looked", last)
        since = max(started, last - OVERLAP)
        self._last_answers, self._answers = self._answers, {}

        updated = f"updated:>={_iso(since)}"
        for pull in await self._search(
            f"involves:@me {updated}", f"user-review-requested:@me {updated}"
        ):
            items = await self._timeline(pull, since)
            self._keep(_event(pull, item) for item in items)
        recent = _iso(now - CHECKS)
        for pull in await self._search(f"is:open involves:@me updated:>={recent}"):
            self._keep([await self._checks(pull, since)])
        self._keep_time("looked", now)

    def _keep(self, events: Iterable[Event | None]) -> None:
        self._journal.append(self.name, [event for event in events if event])

    def _time(self, name: str) -> datetime | None:
        kept = self._journal.fact(f"github.{name}")
        return datetime.fromisoformat(kept) if kept else None

    def _keep_time(self, name: str, at: datetime) -> None:
        self._journal.set_fact(f"github.{name}", at.isoformat())

    async def _search(self, *queries: str) -> list[Any]:
        found = {}
        for query in queries:
            url = httpx.URL("/search/issues", params={"q": f"is:pr {query}", "per_page": PAGE})
            async for page in self._pages(str(url)):
                found.update({pull["html_url"]: pull for pull in page["items"]})
        return list(found.values())

    async def _timeline(self, pull: Any, since: datetime) -> list[Any]:
        """What happened on a pull request from `since` on.

        The timeline is oldest first, so after the first page this reads from the last one back.
        """
        url = f"/repos/{_repo(pull)}/issues/{pull['number']}/timeline?per_page={PAGE}"
        first = await self._get(url)
        items = first.json()
        next_url = first.links.get("last", {}).get("url")
        while next_url:
            page = await self._get(next_url)
            items += page.json()
            previous = page.links.get("prev", {}).get("url")
            done = previous == page.links.get("first", {}).get("url") or any(
                (at := _at(item)) and at < since for item in page.json()
            )
            next_url = None if done else previous
        timed = [(at, item) for item in items if (at := _at(item)) and at >= since]
        return [item for _, item in sorted(timed, key=lambda each: each[0])]

    async def _checks(self, pull: Any, since: datetime) -> Event | None:
        """How the latest commit's checks went, if they've all finished, the last since then."""
        repo, number = _repo(pull), pull["number"]
        sha = (await self._get(f"/repos/{repo}/pulls/{number}")).json()["head"]["sha"]
        url = f"/repos/{repo}/commits/{sha}/check-runs?per_page={PAGE}"
        runs = [run async for page in self._pages(url) for run in page["check_runs"]]
        if not runs or any(run["status"] != "completed" for run in runs):
            return None
        at = max(datetime.fromisoformat(run["completed_at"]) for run in runs)
        if at < since:
            return None
        failed = [run for run in runs if run["conclusion"] not in FINE]
        return Event(
            id=f"github:checks_completed:{repo}#{number}:{sha}:{_iso(at)}",
            name="pull_request.checks_completed",
            at=at,
            data={
                **_about(pull),
                "sha": sha,
                "conclusion": "failure" if failed else "success",
                "failed": ", ".join(f"{run['name']} ({run['conclusion']})" for run in failed)
                or None,
            },
        )

    async def _pages(self, url: str) -> AsyncIterator[Any]:
        next_url: str | None = url
        while next_url:
            page = await self._get(next_url)
            yield page.json()
            next_url = page.links.get("next", {}).get("url")

    async def _get(self, url: str) -> httpx.Response:
        before = self._answers.get(url) or self._last_answers.get(url)
        headers = {"If-None-Match": before.headers["etag"]} if before else {}
        answer = await self._http.get(url, headers=headers)
        if before and answer.status_code == httpx.codes.NOT_MODIFIED:
            answer = before
        answer.raise_for_status()
        # A full page stays the same when another follows it, so its ETag can't be trusted.
        body = answer.json()
        full = isinstance(body, list) and len(body) == PAGE
        if "etag" in answer.headers and not answer.links and not full:
            self._answers[url] = answer
        return answer


def _event(pull: Any, item: Any) -> Event | None:
    """The event for something on a pull request's timeline, if it's one of ours."""
    name, id, at = item.get("event"), item.get("id"), _at(item)
    more: dict[str, Any] = {}
    match name:
        case "commented":
            more = {"body": _shortened(item)}
        case "reviewed":
            more = {"body": _shortened(item), "state": item["state"]}
        case "review_requested":
            team = item.get("requested_team")
            reviewer = _login(item.get("requested_reviewer"))
            organization = _repo(pull).split("/")[0]
            more = {"reviewer": f"{organization}/{team['slug']}" if team else reviewer}
        case "closed" if pull["pull_request"].get("merged_at"):
            return None  # Merging closes it too.
        case "closed" | "merged":
            pass
        case _:
            return None
    if not id or not at:
        return None
    sender = _login(item.get("actor") or item.get("user"))
    return Event(
        id=f"github:{name}:{id}",
        name=f"pull_request.{name}",
        at=at,
        data={**_about(pull), "sender": sender, **more},
    )


def _about(pull: Any) -> dict[str, Any]:
    """What every event says about its pull request."""
    return {
        "repo": _repo(pull),
        "number": pull["number"],
        "title": pull["title"],
        "url": pull["html_url"],
        "author": _login(pull.get("user")),
    }


def _repo(pull: Any) -> str:
    return str(pull["repository_url"]).split("/repos/")[1]


def _login(user: Any) -> str | None:
    # A deleted account has none.
    return user["login"] if user else None


def _shortened(item: Any) -> str:
    body = item.get("body") or ""
    return f"{body[:MAX_BODY]}… (cut short)" if len(body) > MAX_BODY else body


def _at(item: Any) -> datetime | None:
    at = item.get("submitted_at") or item.get("created_at")
    return datetime.fromisoformat(at) if at else None


def _limited_for(answer: httpx.Response) -> float:
    """How many seconds GitHub said to wait."""
    if after := answer.headers.get("retry-after"):
        return float(after)
    if answer.headers.get("x-ratelimit-remaining") == "0":
        return float(answer.headers.get("x-ratelimit-reset", 0)) - time.time()
    return 0


def _now() -> datetime:
    return datetime.now(UTC)


def _iso(at: datetime) -> str:
    return at.isoformat(timespec="seconds").replace("+00:00", "Z")
