"""Starts a few deep agents, for the page to show. Their model is a script, so it needs no key."""

import argparse
import asyncio
from pathlib import Path
from typing import Any

from deepagents import create_deep_agent
from langchain_core.language_models import BaseChatModel
from langchain_core.messages import AIMessage, BaseMessage, ToolMessage
from langchain_core.outputs import ChatGeneration, ChatResult
from switchboard_sdk import Switchboard
from switchboard_sdk.deepagents import SwitchboardMiddleware

SCHEMA = Path(__file__).with_name("schema.sql")


class ScriptedModel(BaseChatModel):
    """Thinks for a while, hands work to its `helpers` all at once, and then answers or fails."""

    seconds: float
    helpers: list[str] = []
    fails: bool = False

    @property
    def _llm_type(self) -> str:
        return "scripted"

    def bind_tools(self, tools: Any, **options: Any) -> Any:
        return self

    def _generate(self, messages: list[BaseMessage], *args: Any, **options: Any) -> ChatResult:
        raise NotImplementedError

    async def _agenerate(
        self, messages: list[BaseMessage], *args: Any, **options: Any
    ) -> ChatResult:
        await asyncio.sleep(self.seconds)
        delegated = any(isinstance(message, ToolMessage) for message in messages)
        if self.helpers and not delegated:
            tasks = [
                {
                    "name": "task",
                    "args": {"description": "Do your part.", "subagent_type": helper},
                    "id": f"call-{helper}",
                }
                for helper in self.helpers
            ]
            answer = AIMessage("", tool_calls=tasks)
        elif self.fails:
            raise RuntimeError("the script says to fail")
        else:
            answer = AIMessage("Done.")
        return ChatResult(generations=[ChatGeneration(message=answer)])


async def run(url: str, name: str, seconds: float, helpers: dict[str, float], fails: bool) -> None:
    agent = create_deep_agent(
        ScriptedModel(seconds=seconds, helpers=list(helpers), fails=fails),
        name=name,
        middleware=[SwitchboardMiddleware(url)],
        subagents=[
            {
                "name": helper,
                "description": f"The {helper}.",
                "system_prompt": f"You're the {helper}.",
                "model": ScriptedModel(seconds=takes),
            }
            for helper, takes in helpers.items()
        ],
    )
    print(f"{name} started")
    try:
        await agent.ainvoke({"messages": [{"role": "user", "content": "Go."}]})
        print(f"{name} succeeded")
    except RuntimeError as error:
        print(f"{name} failed: {error}")


async def main(url: str, pace: float) -> None:
    async with Switchboard(url) as layer:
        if not await layer.select("SELECT name FROM system.projections WHERE name = 'agent_runs'"):
            await layer.run_statement(SCHEMA.read_text())
    async with asyncio.TaskGroup() as group:
        for name, seconds, helpers, fails in [
            ("release-notes", 3, {"changelog-reader": 6, "copy-editor": 9}, False),
            ("bug-triage", 5, {"reproducer": 8}, False),
            ("flaky-tests", 7, {}, True),
            ("dependency-bumps", 10, {}, False),
        ]:
            paced = {helper: takes * pace for helper, takes in helpers.items()}
            group.create_task(run(url, name, seconds * pace, paced, fails))
            await asyncio.sleep(pace)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="http://127.0.0.1:7922", help="the Switchboard server")
    parser.add_argument("--pace", type=float, default=1, help="0.1 is ten times as fast")
    options = parser.parse_args()
    asyncio.run(main(options.url, options.pace))
