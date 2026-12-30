# Task queue

Agents that share out a list of tasks, and a page that shows who has what. [The guide](../../docs/guide/task-queue.md) explains it and says how to run it.

- `schema.sql`: the four events, and the projection that decides who has each task
- `src/queue.ts`: claims, renews and completes a task
- `src/agents.ts`: adds eight tasks and starts three agents, and creates what's in `schema.sql` if it isn't there
- `src/page.ts`: follows the projection with `layer.live`

If the server isn't at `http://127.0.0.1:7922`, pass `--url` to `agents` and set `VITE_SWITCHBOARD_URL` for the page.
