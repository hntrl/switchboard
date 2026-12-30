"""Attaches the bridge's MCP servers and creates the agent's target, whichever aren't there yet.

It subscribes the agent to nothing. What wakes the agent up is for the agent to say.
"""

import asyncio
import logging
import os

import httpx
from switchboard_sdk import Refused, StatementFailed, Switchboard

logger = logging.getLogger("prepare")

SERVERS = ("github", "slack")


async def prepare(layer: Switchboard, bridge: str, url: str, assistant: str) -> None:
    attached = await layer.select("SELECT server FROM system.mcp_servers")
    for server in SERVERS:
        if server not in [row["server"] for row in attached]:
            await layer.run_statement(f"ATTACH MCP SERVER {server} URL '{bridge}/{server}'")
    if not await layer.select("SELECT name FROM system.targets WHERE name = 'agent'"):
        await layer.run_statement(
            "CREATE TARGET agent TYPE langgraph"
            f" OPTIONS (deployment_url = {_text(url)}, assistant = {_text(assistant)})"
        )


def _text(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


async def main() -> None:
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    async with Switchboard("http://127.0.0.1:7922") as layer:
        while True:
            try:
                await prepare(
                    layer,
                    "http://127.0.0.1:7930",
                    os.environ["AGENT_URL"],
                    os.environ["AGENT_ASSISTANT"],
                )
                return
            except (httpx.HTTPError, Refused, StatementFailed) as error:
                # The server, the bridge, or the worker that creates the target type isn't up yet.
                logger.info("trying again: %s", error)
                await asyncio.sleep(2)


if __name__ == "__main__":
    asyncio.run(main())
