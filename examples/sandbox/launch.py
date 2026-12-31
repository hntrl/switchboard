"""Builds the image and starts it in a LangSmith sandbox. If it's there, gives it new settings."""

import io
import json
import os
import subprocess
import tarfile
from collections.abc import Mapping
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import Any
from urllib.parse import urlsplit

from langsmith.sandbox import Sandboxes

NAME = "switchboard"
REPO = Path(__file__).parents[2]
HERE = "/app/examples/sandbox"
GIB = 1024**3


def sandbox(settings: Mapping[str, str]) -> dict[str, Any]:
    """How the sandbox runs. LangSmith's proxy adds the tokens it sends to others to its requests,
    each for one host only, so they're never in it."""

    def rule(name: str, host: str | None, header: str, value: str, *paths: str) -> dict[str, Any]:
        headers = [{"name": header, "type": "opaque", "value": value}]
        only = {"match_paths": [*paths]} if paths else {}
        return {"name": name, "match_hosts": [host], "headers": headers, **only}

    agent = urlsplit(settings["AGENT_URL"]).hostname
    rules = [
        rule("github", "api.github.com", "Authorization", f"Bearer {settings['GITHUB_TOKEN']}"),
        rule("agent", agent, "X-Api-Key", settings["LANGSMITH_API_KEY"]),
    ]
    # What else the deployment asks for, if it has a login of its own.
    for header, value in json.loads(settings.get("AGENT_HEADERS") or "{}").items():
        rules[-1]["headers"].append({"name": header, "type": "opaque", "value": value})
    if slack := settings.get("SLACK_APP_TOKEN"):
        path = "/api/apps.connections.open"
        rules.append(rule("slack", "slack.com", "Authorization", f"Bearer {slack}", path))
    inside = ("AGENT_URL", "AGENT_ASSISTANT", "SWITCHBOARD_AGENT_TOKEN")
    return {
        "name": NAME,
        "snapshot": NAME,
        # It stays on, and is never deleted, since the log is on its disk.
        "idle_ttl_seconds": 0,
        "delete_after_stop_seconds": 0,
        "startup_command": ["/app/.venv/bin/supervisord", "-c", f"{HERE}/supervisord.conf"],
        "run_config": {
            "user": "switchboard",
            "work_dir": HERE,
            "env_vars": {
                "GITHUB_TOKEN": "added-outside",
                "SLACK_APP_TOKEN": "added-outside",
                # The proxy has to know the two that it asks for.
                **{name: settings[name] for name in (*inside, "SWITCHBOARD_OPERATOR_TOKEN")},
            },
        },
        "proxy_config": {"rules": rules},
    }


def main() -> None:
    options = sandbox(os.environ)
    with Sandboxes() as sandboxes, TemporaryDirectory() as context:
        if any(each.name == NAME for each in sandboxes.list_sandboxes()):
            sandboxes.boxes.update(
                NAME, proxy_config=options["proxy_config"], run_config=options["run_config"]
            )
            print(f"`{NAME}` was there already, and has the settings now")
            return
        # All of the folder is uploaded, so it has only what's committed: no .env and no builds.
        archive = subprocess.run(
            ["git", "archive", "HEAD"], cwd=REPO, check=True, capture_output=True
        )
        with tarfile.open(fileobj=io.BytesIO(archive.stdout)) as files:
            files.extractall(context, filter="data")
        sandboxes.create_snapshot_from_dockerfile(
            NAME,
            "examples/sandbox/Dockerfile",
            32 * GIB,
            context=context,
            vcpus=4,
            timeout=3600,
            on_build_log=lambda text: print(text, end=""),
        )
        sandboxes.boxes.create(**options)
    print(f"`{NAME}` is starting")


if __name__ == "__main__":
    main()
