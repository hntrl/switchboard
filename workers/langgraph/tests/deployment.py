"""Stands in for a LangGraph deployment that serves graph.py.

The routes, fields and statuses are the ones `langgraph dev` (langgraph-api 0.20) was recorded
answering with. The suite passes on that too, which is what keeps this one honest.
"""

import json
import re
import time
from collections import defaultdict
from collections.abc import Iterator
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from queue import Queue
from threading import Event, Thread
from typing import Any
from urllib.parse import parse_qs, urlsplit
from uuid import uuid4

from record import record

ASSISTANTS = {"call-notes": "24e96b63-a2fc-5deb-9a2d-0504ea6d06d2"}


class Deployment:
    def __init__(self) -> None:
        self.threads: dict[str, dict[str, Any]] = {}
        self.runs: dict[str, list[dict[str, Any]]] = defaultdict(list)
        self.ended: dict[str, Event] = {}
        self.lanes: dict[str, Queue[tuple[dict[str, Any], Any, Any]]] = {}

    def create_thread(self, body: dict[str, Any]) -> tuple[int, Any]:
        id = body["thread_id"]
        if id not in self.threads:
            self.threads[id] = {
                "thread_id": id,
                "metadata": body["metadata"],
                "status": "idle",
                "values": None,
                "error": None,
            }
            self.lanes[id] = Queue()
            Thread(target=self.work, args=(id,), daemon=True).start()
        elif body.get("if_exists") != "do_nothing":
            return 409, {"detail": f"Thread with ID {id} already exists"}
        return 200, self.threads[id]

    def create_run(self, thread: str, body: dict[str, Any]) -> tuple[int, Any]:
        name = body["assistant_id"]
        if name not in ASSISTANTS:
            return 422, {"detail": f"Invalid assistant: '{name}'."}
        assert body["multitask_strategy"] == "enqueue"
        run = {
            "run_id": str(uuid4()),
            "thread_id": thread,
            "assistant_id": ASSISTANTS[name],
            "status": "pending",
            "metadata": {"assistant_id": ASSISTANTS[name], **body["metadata"]},
            "multitask_strategy": "enqueue",
        }
        self.runs[thread].insert(0, run)
        self.ended[run["run_id"]] = Event()
        self.lanes[thread].put((run, body["input"], body["context"]))
        return 200, dict(run)

    def work(self, id: str) -> None:
        """Runs a thread's runs in turn, as graph.py would."""
        thread = self.threads[id]
        while True:
            run, given, context = self.lanes[id].get()
            run["status"] = "running"
            values = thread["values"] or {}
            events = values.get("events", []) + given.get("events", [])
            thread["values"] = {**values, **given, "events": events}
            thread.update(status="idle", error=None)
            does = events[-1].get("does") if events else None
            if does == "wait":
                time.sleep(2)
            if does == "record":
                record(events[-1], context)
            if does == "ask":
                thread["status"] = "interrupted"
            if does == "fail":
                thread["status"] = "error"
                thread["error"] = {"error": "ValueError", "message": "no transcript"}
            run["status"] = "error" if does == "fail" else "success"
            self.ended[run["run_id"]].set()

    def answer(self, method: str, target: str, body: Any) -> tuple[int, Any]:
        url = urlsplit(target)
        if (method, url.path) == ("POST", "/threads"):
            return self.create_thread(body)
        path = re.fullmatch(r"/threads/([^/]+)(/runs)?(?:/([^/]+))?(/join)?", url.path)
        if not path or path[1] not in self.threads:
            return 404, {"detail": "Not Found"}
        thread, runs, id, join = path.groups()
        if not runs:
            return 200, self.threads[thread]
        if method == "POST":
            return self.create_run(thread, body)
        if not id:
            query = parse_qs(url.query)
            fields = query.get("select")
            listed = self.runs[thread][: int(query.get("limit", ["10"])[0])]
            return 200, [{k: v for k, v in r.items() if not fields or k in fields} for r in listed]
        if not join:
            return 200, next(run for run in self.runs[thread] if run["run_id"] == id)
        self.ended[id].wait()
        return 200, self.threads[thread]["values"]


@contextmanager
def deployment(failures: list[int], keys: list[str | None]) -> Iterator[str]:
    """Serves one, and gives its URL. It answers the next requests with `failures` while there
    are any, and adds the API key of each request to `keys`, or its `x-secret`."""
    served = Deployment()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            length = int(self.headers.get("content-length", 0))
            body = json.loads(self.rfile.read(length) or "null")
            keys.append(self.headers.get("x-secret") or self.headers.get("x-api-key"))
            if failures:
                status, answer = failures.pop(0), {"detail": "unavailable"}
            else:
                status, answer = served.answer(self.command, self.path, body)
            text = json.dumps(answer).encode()
            self.send_response(status)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(text)))
            self.end_headers()
            self.wfile.write(text)

        do_POST = do_GET

        def log_message(self, *_: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
