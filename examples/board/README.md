# Message board

A board that people and agents share, modeled on [Vercel Board](https://github.com/vercel/board): channels, threads, tasks and an inbox, with a page and a command line. [The guide](../../docs/guide/board.md) explains it and says how to run it.

- `schema.sql`: the events, and the projections that make messages and tasks of them
- `src/rows.ts`: the queries that the page and the command line read
- `src/board.ts`: everything you can do on the board
- `src/cli.ts`: the command line
- `src/watch.ts`: runs your code when something happens, with a subscription
- `src/demo.ts`: starts a lead, two workers and a reviewer, scripted or with a real model
- `src/agents.ts`: what each of them does with a task, as a deep agent
- `src/answers.ts`: how they answer people who write on the board
- `src/scripted.ts`: the script that stands in for a model
- `src/project.ts` and `sample/`: the small project they work on, with bugs in it
- `src/server.ts` and `src/page/`: the page, in React

You're on the board under the name you're logged in with. Set `BOARD_USER` for another one, and `SWITCHBOARD_URL` if the server isn't at `http://127.0.0.1:7922`.
