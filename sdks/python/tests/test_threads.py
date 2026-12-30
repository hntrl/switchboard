from switchboard_sdk import Lease, thread_id


def of(origin: str, named: str | None) -> str:
    return thread_id(Lease("", "", "a", origin, {"thread_id": named}, 1, "", [], []))


def test_a_threads_id_is_the_options_or_stands_for_it_or_is_the_keys_own() -> None:
    # sdks/ts makes the same ones.
    assert of("s", None) == "8bc23dbc-50ba-5b7e-aa70-a61ad2a8b2df"
    assert of("s", "a") == "21b3c78f-ba06-5a22-899e-018d75b22097"
    assert of("other", "a") == of("s", "a")
    assert of("s", "0197A3C0-7E1D-7C0B-8F0E-3B1F2A4C5D6E") == "0197a3c0-7e1d-7c0b-8f0e-3b1f2a4c5d6e"
