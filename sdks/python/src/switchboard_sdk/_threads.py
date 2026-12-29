import re
from uuid import NAMESPACE_URL, uuid5

from ._client import Lease

UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", re.IGNORECASE)


def thread_id(lease: Lease) -> str:
    """The thread to deliver to, for a target type with the option `thread_id TEXT`.

    It's a UUID, as harnesses take those: the option's own, or else the one its text always stands
    for. When it isn't set, each key has a thread of its own.
    """
    named: str | None = lease.options.get("thread_id")
    if named is None:
        return str(uuid5(uuid5(NAMESPACE_URL, f"switchboard:{lease.origin}"), lease.key))
    if UUID.fullmatch(named):
        return named.lower()
    return str(uuid5(uuid5(NAMESPACE_URL, "switchboard:"), named))
