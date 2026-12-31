"""Who the deployment lets in."""

from typing import Any

import pytest
from langgraph_sdk import Auth
from managed_deepagents._identity_auth import build_managed_auth

from identity import identity


async def test_only_the_secret_gets_in(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("MDA_INGRESS_SECRET", "secret")
    authenticate: Any = build_managed_auth(identity)._authenticate_handler
    user = {b"x-mda-user-id": b"switchboard"}
    secret = {**user, b"x-mda-ingress-secret": b"secret"}
    # The worker sends its LangSmith key too, if it has one.
    for headers in (secret, {**secret, b"x-api-key": b"another key of the workspace"}):
        assert (await authenticate(headers=headers))["identity"] == "switchboard"
    for headers in (
        {},
        user,
        {**user, b"x-mda-ingress-secret": b"another"},
        {**user, b"x-api-key": b"another key of the workspace"},
        {b"x-api-key": b"another key of the workspace"},
    ):
        with pytest.raises(Auth.exceptions.HTTPException) as refused:
            await authenticate(headers=headers)
        assert refused.value.status_code == 401
