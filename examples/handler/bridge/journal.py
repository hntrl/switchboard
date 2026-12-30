"""What the bridge has seen, in order, on disk.

A client's cursor is a place in it, so neither side's restart loses anything.
"""

import json
import sqlite3
from collections.abc import Iterable
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Any
from uuid import uuid4

KEEP = "-30 days"
SCHEMA = """
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  server TEXT NOT NULL,
  id TEXT NOT NULL,
  name TEXT NOT NULL,
  at TEXT NOT NULL,
  data TEXT NOT NULL,
  kept_at TEXT NOT NULL DEFAULT (datetime('now')),
  UNIQUE (server, id)
);
CREATE TABLE IF NOT EXISTS facts (key TEXT PRIMARY KEY, value TEXT NOT NULL);
"""


@dataclass(frozen=True)
class Event:
    id: str
    """The same for the same occurrence, however often it's seen: the journal keeps the first."""
    name: str
    at: datetime
    data: dict[str, Any]


@dataclass(frozen=True)
class Page:
    events: list[tuple[str, Event]]
    """Each with the cursor after it."""
    cursor: str
    has_more: bool
    truncated: bool
    """Some events after the cursor are gone."""


class Journal:
    def __init__(self, file: str | Path) -> None:
        self._db = sqlite3.connect(file, isolation_level=None)
        self._db.executescript(SCHEMA)
        # Tells this journal's cursors from those of one that was lost.
        self._epoch = self.fact("epoch") or uuid4().hex[:8]
        self.set_fact("epoch", self._epoch)

    def close(self) -> None:
        self._db.close()

    def fact(self, key: str) -> str | None:
        row = self._db.execute("SELECT value FROM facts WHERE key = ?", (key,)).fetchone()
        return row and str(row[0])

    def set_fact(self, key: str, value: str) -> None:
        self._db.execute("INSERT OR REPLACE INTO facts VALUES (?, ?)", (key, value))

    def append(self, server: str, events: Iterable[Event]) -> None:
        self._db.executemany(
            "INSERT OR IGNORE INTO events (server, id, name, at, data) VALUES (?, ?, ?, ?, ?)",
            [(server, e.id, e.name, e.at.isoformat(), json.dumps(e.data)) for e in events],
        )
        self._db.execute("DELETE FROM events WHERE kept_at < datetime('now', ?)", (KEEP,))

    def read(self, server: str, name: str, cursor: str | None, limit: int) -> Page:
        """The events called `name` after `cursor`, or none and the end if there's no cursor."""
        # The last place given out, even if its event is gone.
        head = self._number("SELECT seq FROM sqlite_sequence WHERE name = 'events'", 0)
        if cursor is None:
            return Page([], self._cursor(head), has_more=False, truncated=False)
        epoch, _, place = cursor.partition(".")
        known = epoch == self._epoch and place.isdecimal()
        after = int(place) if known else 0
        rows = self._db.execute(
            "SELECT seq, id, name, at, data FROM events"
            " WHERE server = ? AND name = ? AND seq > ? ORDER BY seq LIMIT ?",
            (server, name, after, limit + 1),
        ).fetchall()
        events = [
            (self._cursor(seq), Event(id, name, datetime.fromisoformat(at), json.loads(data)))
            for seq, id, name, at, data in rows[:limit]
        ]
        has_more = len(rows) > limit
        dropped = self._number("SELECT min(seq) - 1 FROM events", head)
        return Page(
            events,
            events[-1][0] if has_more else self._cursor(head),
            has_more,
            truncated=not known or after < dropped,
        )

    def _cursor(self, seq: int) -> str:
        return f"{self._epoch}.{seq}"

    def _number(self, query: str, default: int) -> int:
        row = self._db.execute(query).fetchone()
        return default if row is None or row[0] is None else int(row[0])
