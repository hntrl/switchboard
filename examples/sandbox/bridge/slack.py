"""Messages where the bridge's Slack app is a member, over Socket Mode.

Slack sends an app's events over a socket or to a URL, never both. So this needs an app of its own,
which slack-app.yaml is for.

Slack sends again what isn't acknowledged, and it's only acknowledged once it's in the journal.
"""

import asyncio
import logging
from datetime import UTC, datetime
from typing import Any, Self

from slack_sdk.socket_mode.async_client import AsyncBaseSocketModeClient
from slack_sdk.socket_mode.request import SocketModeRequest
from slack_sdk.socket_mode.response import SocketModeResponse
from slack_sdk.socket_mode.websockets import SocketModeClient
from slack_sdk.web.async_client import AsyncWebClient

from .events import EventType
from .journal import Event, Journal

logger = logging.getLogger(__name__)

RETRY = 30.0
# Those a person writes. Edits, joins and the like have others.
WRITTEN = (None, "file_share", "thread_broadcast")


class Slack:
    name = "slack"
    events = (
        EventType(
            "message.posted",
            "A person posted a message where the bridge's Slack app is a member.",
            dict.fromkeys(
                ("channel", "channel_type", "thread_ts", "ts", "sender", "text", "quoted"), "string"
            ),
        ),
    )

    def __init__(
        self, journal: Journal, token: str, api: str = AsyncWebClient.BASE_URL, ping: float = 10
    ) -> None:
        self._journal = journal
        self._token = token
        self._api = api
        self._ping = ping
        self._problem = "it hasn't connected to Slack yet"
        self._client: SocketModeClient | None = None
        self._connecting: asyncio.Task[None] | None = None

    async def __aenter__(self) -> Self:
        """Connects, and stays connected. It keeps trying, so GitHub's events don't wait for it."""
        web = AsyncWebClient(base_url=self._api)
        self._client = SocketModeClient(self._token, web_client=web, ping_interval=self._ping)
        self._client.socket_mode_request_listeners.append(self._receive)
        self._connecting = asyncio.create_task(self._connect(self._client))
        return self

    async def __aexit__(self, *_: object) -> None:
        if self._connecting:
            self._connecting.cancel()
            await asyncio.wait([self._connecting])
        if self._client:
            await self._client.close()  # type: ignore[no-untyped-call]

    async def problem(self) -> str | None:
        connected = self._client and await self._client.is_connected()
        return None if connected else self._problem

    async def _connect(self, client: SocketModeClient) -> None:
        """The first time. After that, the client does it by itself."""
        while True:
            try:
                await client.connect()  # type: ignore[no-untyped-call]
                self._problem = "the connection to Slack is gone"
                return
            except Exception as error:
                self._problem = f"can't connect to Slack: {error}"
                logger.warning(self._problem)
            await asyncio.sleep(RETRY)

    async def _receive(self, client: AsyncBaseSocketModeClient, request: SocketModeRequest) -> None:
        event = _event(request.payload)
        if event:
            self._journal.append(self.name, [event])
        await client.send_socket_mode_response(SocketModeResponse(request.envelope_id))


def _event(payload: dict[str, Any]) -> Event | None:
    message = payload.get("event", {})
    sender = message.get("user")
    if (
        message.get("type") != "message"
        or message.get("subtype") not in WRITTEN
        or not sender
        # An agent that posts could otherwise wake itself up.
        or message.get("bot_id")
    ):
        return None
    channel, ts = message["channel"], message["ts"]
    return Event(
        id=f"slack:{channel}:{ts}",
        name="message.posted",
        at=datetime.fromtimestamp(float(ts), UTC),
        data={
            "channel": channel,
            "channel_type": message.get("channel_type"),
            "thread_ts": message.get("thread_ts", ts),
            "ts": ts,
            "sender": sender,
            "text": message.get("text", ""),
            "quoted": _quoted(message),
        },
    )


def _quoted(message: dict[str, Any]) -> str | None:
    """What was forwarded or attached: other people's words, so apart from the message's own."""
    parts = [
        "\n".join(filter(None, (each.get("author_name"), each.get("from_url"), _text(each))))
        for each in message.get("attachments", [])
    ]
    for file in message.get("files", []):
        parts.append(f"File {file.get('name') or 'without a name'}: {file.get('permalink', '')}")
    return "\n\n".join(parts) or None


def _text(attachment: dict[str, Any]) -> str | None:
    return attachment.get("text") or attachment.get("fallback")
