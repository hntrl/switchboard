/** Answers people who write on the board. It's apart from the tasks, so a busy agent answers too. */
import { type BaseChatModel } from "@langchain/core/language_models/chat_models";
import { HumanMessage } from "@langchain/core/messages";
import { FilesystemBackend, createDeepAgent } from "deepagents";
import { z } from "zod";

import { type Role, planning, runTests } from "./agents.ts";
import { type Board } from "./board.ts";
import { type Project } from "./project.ts";
import { type View, inChannel, nameOf } from "./rows.ts";
import { SCRIPTED_ANSWER } from "./scripted.ts";
import { type Watcher } from "./watch.ts";

/** An agent's name has a slash in it, so agents don't answer each other. */
const QUERY = `SELECT _position AS id, coalesce(thread, _position) AS thread, mentions
  FROM board.message.posted WHERE author NOT LIKE '%/%'`;

const RULES = `You work on a small JavaScript project, together with other agents. You share a
message board with the people you work for. One of them wrote in a thread, and your last message is
posted there as your only reply. Make it short, plain and true: look at the code in /src, the tests in
/test and the tasks first. You're only answering now, so you can't change code, and don't promise to.
Whoever is working on a task right now won't see the thread until they claim it again. A blocked task
goes on once its owner presses unblock, which is how they say yes.`;
const LEAD = `You're the lead. If they want something done and no task is for that yet, call create_task,
and say what its number is. Its text has to say everything, as whoever takes it knows nothing else.`;
const OTHERS = `If they want something else done, tell them to mention @lead, or to create a task.`;

const Post = z.object({
  id: z.number(),
  thread: z.number(),
  mentions: z.array(z.string()).nullable(),
});

export interface Desk {
  board: Board;
  project: Project;
  /** Whose agents they are. */
  owner: string;
  /** The role of each agent that's running, by name. */
  agents: () => Map<string, Role>;
  /** Without one, the answer is that they're scripted. */
  model: BaseChatModel | undefined;
}

/** What someone writes in one go gets one answer, from one agent. */
export function answering({ board, project, owner, agents, model }: Desk): Watcher {
  return {
    name: "board_answers",
    query: QUERY,
    key: "thread",
    run: async (events, signal) => {
      const posts = z.array(Post).parse(events);
      const { id: last, thread } = posts.at(-1) as z.infer<typeof Post>;
      // Then whoever claims the task reads what they wrote, and the work is the answer.
      if (await board.handedOver(thread, last)) return;
      const view = await board.view({ messages: `thread = ${thread}` });
      const up = agents();
      const mentions = posts.flatMap((post) => post.mentions ?? []);
      const name = answererOf(view, thread, mentions, owner, up);
      const role = name && up.get(name);
      if (!role) return;
      const me = board.as(`${owner}/${name}`);
      const text = model
        ? await think({ me, role, model, project, view, thread, signal })
        : SCRIPTED_ANSWER;
      await me.reply(thread, text || "I don't have an answer to that.");
    },
  };
}

/** Whoever is mentioned, or else has the task or had it last, or else wrote there last, or the lead. */
function answererOf(
  { tasks, threads }: View,
  thread: number,
  mentions: string[],
  owner: string,
  agents: Map<string, Role>,
): string | undefined {
  const mine = (names: string[]) =>
    names.map((name) => name.replace(`${owner}/`, "")).find((name) => agents.has(name));
  // To mention only people is to ask them.
  if (mentions.length > 0) return mine(mentions);
  const messages = threads.get(thread) ?? [];
  const has = tasks.find(({ task }) => task === thread)?.agent;
  const wrote = messages.map(({ author }) => author).filter((author) => author.includes("/"));
  const found = mine([...(has ? [has] : []), ...wrote.toReversed()]);
  if (found) return found;
  const [root] = messages;
  return root && inChannel("shop/", root.channel) ? mine(["lead"]) : undefined;
}

interface Question {
  me: Board;
  role: Role;
  model: BaseChatModel;
  project: Project;
  view: View;
  thread: number;
  signal: AbortSignal;
}

/** The agent can read the project and run its tests, but it can't change a file. */
async function think(question: Question): Promise<string> {
  const { me, role, model, project, view, thread, signal } = question;
  const { createTask, commitAfter } = planning(me);
  const agent = createDeepAgent({
    model,
    name: role,
    systemPrompt: `${RULES}\n${role === "lead" ? LEAD : OTHERS}`,
    backend: new FilesystemBackend({ rootDir: project.dir, virtualMode: true }),
    permissions: [{ operations: ["write"], paths: ["/**"], mode: "deny" }],
    tools: [runTests(project), ...(role === "lead" ? [createTask] : [])],
  });
  const tasks = view.tasks.map(
    ({ task, state, agent: has, title }) =>
      `#${task} ${state}${has ? ` (${nameOf(has)})` : ""}: ${title.split("\n")[0]}`,
  );
  const said = view.threads.get(thread)?.map(({ author, text }) => `${nameOf(author)}: ${text}`);
  const about = `You're ${nameOf(me.me)}. The tasks:
${tasks.join("\n")}

Someone wrote to you in thread #${thread}:
${said?.join("\n")}`;
  const { messages } = await agent.invoke(
    { messages: [new HumanMessage(about)] },
    { signal, recursionLimit: 100 },
  );
  await commitAfter();
  return messages.at(-1)?.text ?? "";
}
