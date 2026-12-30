import type { APIRoute } from "astro";

import { getPages } from "../lib/docs.ts";
import { GITHUB, markdownUrl } from "../lib/links.ts";

/** Where the homepage's prompt sends an agent. */
export const GET: APIRoute = async () => {
  const pages = (await getPages()).map(({ id, title, description }) => {
    const about = description ? `: ${description}` : "";
    return `- [${title}](${markdownUrl(id)})${about}`;
  });
  return new Response(`# Start with Switchboard

You're helping someone set up Switchboard, which is for building event driven agents. When something happens, it starts the agent that should handle it, and every agent can look up what happened before. Everything goes through one SQL tool. The source is at ${GITHUB}.

1. Read [Getting started](${markdownUrl("guide/getting-started")}) and follow it: run the server, which needs no database, then connect this client to it.
2. Read the server's MCP instructions, or skills/switchboard/SKILL.md in the source, before you write any SQL. The dialect looks like Postgres, but it's a small language of its own.
3. Ask what should happen on which events. Then create the event types, targets and subscriptions for it. [Workers](${markdownUrl("workers/overview")}) says how to run Codex, Claude, Pi or LangGraph on them.

Ask before you run a worker. It starts agents that can change files, with the login of whoever runs it.

## Pages

${pages.join("\n")}
`);
};
