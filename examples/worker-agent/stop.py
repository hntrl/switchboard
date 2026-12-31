"""Stops the agent: ends its runs, and drops what would start more.

Its events and projections stay, and so do the definitions of the subscriptions, which are printed.
"""

import asyncio
import json
import os

from langgraph_sdk import get_client
from langgraph_sdk.errors import NotFoundError
from switchboard_sdk import Switchboard

TARGET = "agent"


async def stop(switchboard: Switchboard, deployment: str) -> None:
    headers = json.loads(os.environ.get("DEPLOYMENT_HEADERS") or "{}")
    async with get_client(url=deployment, headers=headers) as client:
        while True:
            try:
                await client.runs.cancel_many(status="all")
            except NotFoundError:
                pass  # There are none.
            # A run can still have made one before it ended, so look until there's none left.
            found = await switchboard.select(
                f"SELECT name, query FROM system.subscriptions WHERE deliver_to = '{TARGET}'"
            )
            if not found:
                return
            for subscription in found:
                print(f"dropping {subscription['name']}: {subscription['query']}")
                await switchboard.run_statement(f'DROP SUBSCRIPTION "{subscription["name"]}"')


async def main() -> None:
    async with Switchboard(os.environ["SWITCHBOARD_URL"]) as switchboard:
        await stop(switchboard, os.environ["DEPLOYMENT_URL"])


if __name__ == "__main__":
    asyncio.run(main())
