"""Which model answers. All of them are called through LangSmith's LLM Gateway, with its key."""

import os
import re
from functools import cache

from langchain.chat_models import init_chat_model
from langchain_core.language_models import BaseChatModel


def checked(name: str) -> str:
    """`name`, if it's a model on the gateway. Any other would need a provider's own key."""
    if not re.fullmatch(r"langsmith:[^/\s]+/\S+", name):
        raise ValueError(f"a model is named `langsmith:<provider>/<model>`, not `{name}`")
    return name


@cache
def chat_model(name: str) -> BaseChatModel:
    return init_chat_model(checked(name))


DEFAULT_MODEL = checked(os.environ.get("DEFAULT_MODEL") or "langsmith:anthropic/claude-opus-5-6")
"""The model of a run whose context doesn't name one."""
