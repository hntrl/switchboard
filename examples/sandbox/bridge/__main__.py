import asyncio
import logging
import os

import uvicorn

from .events import app
from .github import GitHub
from .journal import Journal
from .slack import Slack


async def main() -> None:
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    logging.getLogger("httpx").setLevel(logging.WARNING)
    journal = Journal(os.environ.get("BRIDGE_DATA", "bridge.db"))
    slack = Slack(journal, os.environ["SLACK_APP_TOKEN"])
    github = GitHub(journal, os.environ["GITHUB_TOKEN"])
    port = int(os.environ.get("BRIDGE_PORT", "7930"))
    # There's no login, so it stays on loopback, like Switchboard.
    config = uvicorn.Config(app(journal, [slack, github]), port=port, access_log=False)
    async with slack, github:
        await uvicorn.Server(config).serve()
    journal.close()


if __name__ == "__main__":
    asyncio.run(main())
