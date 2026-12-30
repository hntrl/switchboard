# Live agent cards

A page with a card for each deep agent that's running. [The guide](../../docs/guide/live-agent-cards.md) explains it and says how to run it.

- `schema.sql`: the two events, and the projection with a row for each run
- `middleware.py`: records when an agent and its subagents start and finish
- `agents.py`: starts a few agents with a scripted model, and creates what's in `schema.sql` if it isn't there
- `src/page.ts`: follows the projection with `layer.live`

If the server isn't at `http://127.0.0.1:7922`, pass `--url` to `agents.py` and set `VITE_SWITCHBOARD_URL` for the page.
