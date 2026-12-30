/** Deep agents that take tasks from the board, and work on the sample project. */
import { type BaseChatModel } from "@langchain/core/language_models/chat_models";
import { HumanMessage } from "@langchain/core/messages";
import { type StructuredToolInterface, tool } from "@langchain/core/tools";
import { GraphRecursionError } from "@langchain/langgraph";
import { FilesystemBackend, createDeepAgent } from "deepagents";
import { z } from "zod";

import { type Board, type Claim, Refused } from "./board.ts";
import { type Project, type TestRun, count } from "./project.ts";
import { nameOf } from "./rows.ts";

/** The channels that the tasks are in. Each role takes the tasks of its own. */
export const QUEUES = {
  lead: "shop/plan",
  worker: "shop/bugs",
  reviewer: "shop/reviews",
} as const;
export type Role = keyof typeof QUEUES;

const RULES = `You work on a small JavaScript project, together with other agents. You share a
message board, and you have one task from it. Its thread is the work log: write short, plain replies
there for what you find and what you do. When you're done, call complete with one sentence on the
outcome. If you can't or shouldn't do it, call ask and say what you need. The owner answers in the
thread and unblocks the task, and that's a yes. Do only what the task says. The code is in /src, and
the tests of /src/cart.js are in cart.test.js, which is /test/cart.test.js.`;

const ROLES: Record<Role, string> = {
  lead: `You're the lead. You never change code yourself.
If your task is a goal, run all the tests, and call create_task once for each file that needs work.
Start its text with one line that says what's wrong, as in "Fix cart.test.js: an empty cart costs
nothing". Then name the file it may change and the tests that have to pass, as whoever takes it knows
nothing else. Each one gets a review too, so don't create those. Then complete your task.
If your task is to commit, call commit. The first time, it asks the owner for you. Once they've said
yes it commits what passes, so tests that still fail are no reason not to call it.`,
  worker: `You fix one thing. Run its tests, read the code, find the cause, and change as little as you
can. Never change a test to make it pass. Run the tests again before you complete the task.`,
  reviewer: `You check a fix that someone else made. Look at what changed, run the tests on the original
code and on the changed code, and look for a case that the fix gets wrong. Complete the task if the
fix is right. If it isn't, or if a test was changed, call ask and say what's wrong.`,
};

export interface Shop {
  board: Board;
  project: Project;
  /** Who the agents ask. */
  owner: string;
  /** Seconds that a claim lasts. It's renewed three times in that. */
  lease: number;
}

/** Works on one task until it's settled. If `signal` aborts, it just stops, as in a crash. */
export async function work(
  { board, project, owner, lease }: Shop,
  role: Role,
  { task, id, before }: Claim,
  model: BaseChatModel,
  signal: AbortSignal,
): Promise<void> {
  const lost = new AbortController();
  const over = new AbortController();
  const renewing = setInterval(
    () => {
      board.renew(task, lease, id).catch((error: unknown) => {
        if (error instanceof Refused) lost.abort();
      });
    },
    (lease * 1000) / 3,
  );
  /**
   * Completes the task, or has it wait for its owner. That stops the agent too, or it would go on
   * writing in a thread that isn't its work anymore.
   */
  const settle = async (how: "complete" | "block", note: string) => {
    clearInterval(renewing);
    try {
      await board[how](task, note, id);
    } catch (error) {
      if (error instanceof Refused) lost.abort();
      throw error;
    }
    if (how === "block") await board.reply(task, `@${owner} ${note}`);
    over.abort();
    return "That's all.";
  };
  try {
    const { threads } = await board.view({ messages: `thread = ${task}` });
    const [root, ...replies] = threads.get(task) ?? [];
    if (before && before !== board.me)
      await board.reply(task, `Taking over from ${nameOf(before)}.`);
    const approvedBy = await board.unblockedBy(task);
    const log = replies.map(({ author, text }) => `${nameOf(author)}: ${text}`).join("\n");
    const agent = createDeepAgent({
      model,
      name: role,
      systemPrompt: `${RULES}\n\n${ROLES[role]}`,
      backend: new FilesystemBackend({ rootDir: project.dir, virtualMode: true }),
      tools: toolsOf(role, { board, project, task, settle, approved: Boolean(approvedBy) }),
    });
    const about = [`Task #${task}: ${root?.text}`];
    if (log) about.push(`The thread so far:\n${log}`);
    about.push(
      `You have this task now. If the thread says that it isn't yours, that's out of date.`,
    );
    if (approvedBy)
      about.push(
        `${nameOf(approvedBy)} unblocked it, and that's a yes to what was asked. Go ahead.`,
      );
    const { messages } = await agent.invoke(
      { messages: [new HumanMessage(about.join("\n\n"))] },
      { signal: AbortSignal.any([signal, lost.signal, over.signal]), recursionLimit: 100 },
    );
    if (!over.signal.aborted)
      await settle("block", messages.at(-1)?.text || "I stopped without a result. Try again?");
  } catch (error) {
    if (over.signal.aborted) return;
    if (error instanceof GraphRecursionError)
      return void (await settle("block", "This took me too many steps. Shall I go on?"));
    if (lost.signal.aborted) throw new Refused("claim_lost", "The claim ran out.");
    throw error;
  } finally {
    clearInterval(renewing);
  }
}

/** Claims the oldest task that's ready for this role, and works on it. */
export async function workOnNext(
  shop: Shop,
  role: Role,
  model: BaseChatModel,
  signal: AbortSignal,
  onClaim: (task: number) => void = () => {},
): Promise<void> {
  const queue = { channel: QUEUES[role] };
  const claim = await shop.board.claimReady(queue, { seconds: shop.lease, wait: 60, signal });
  if (!claim) return;
  onClaim(claim.task);
  await work(shop, role, claim, model, signal);
}

const testFile = z.string().describe("Such as cart.test.js");

export function runTests(project: Project) {
  return tool(
    async ({ test, original }) => JSON.stringify(await project.run(test, original).catch(String)),
    {
      name: "run_tests",
      description: "Runs one file of tests, or all of them.",
      schema: z.object({
        test: testFile.optional(),
        original: z.boolean().optional().describe("Run them on the code from before any change"),
      }),
    },
  );
}

/** A tool that creates tasks, and what to call after the last one, to have the fixes committed. */
export function planning(board: Board) {
  const reviews: number[] = [];
  const createTask = tool(
    async ({ test, text }) => {
      const fix = await board.post(QUEUES.worker, text);
      await board.createTask(fix);
      const review = await board.post(QUEUES.reviewer, `Review the fix for #${fix}: ${test}`);
      await board.createTask(review, { needs: [fix] });
      reviews.push(review);
      return `The task is #${fix}, and its review is #${review}.`;
    },
    {
      name: "create_task",
      description: "Creates a task to fix something, and one to review the fix.",
      schema: z.object({ test: testFile, text: z.string() }),
    },
  );
  const commitAfter = async () => {
    if (reviews.length === 0) return;
    const commit = await board.post(QUEUES.lead, "Commit the fixes, once they're reviewed");
    await board.createTask(commit, { needs: reviews });
  };
  return { createTask, commitAfter };
}

interface Work extends Pick<Shop, "board" | "project"> {
  task: number;
  settle: (how: "complete" | "block", note: string) => Promise<string>;
  /** Whether the owner said yes to what the task was blocked for. */
  approved: boolean;
}

function toolsOf(role: Role, { board, project, task, settle, approved }: Work) {
  const { createTask, commitAfter } = planning(board);

  const everyone = [
    runTests(project),
    tool(async ({ text }) => `It's #${await board.reply(task, text)}.`, {
      name: "reply",
      description: "Writes in the task's thread.",
      schema: z.object({ text: z.string().describe("Markdown") }),
    }),
    tool(({ question }) => settle("block", question), {
      name: "ask",
      description: "Asks the owner, and has the task wait until they say yes.",
      schema: z.object({ question: z.string() }),
    }),
  ];

  /** The numbers in the result are from a run of its own, whatever the agent says. */
  const completeTested = tool(
    async ({ test, result }) => {
      const runs = await project.run(test).catch(String);
      if (typeof runs === "string" || !pass(runs)) return `Not completed: ${JSON.stringify(runs)}`;
      return settle("complete", `${count(runs)}. ${result}`);
    },
    {
      name: "complete",
      description: "Finishes the task. It runs the tests, and only works if they pass.",
      schema: z.object({ test: testFile, result: z.string() }),
    },
  );

  const byRole: Record<Role, StructuredToolInterface[]> = {
    worker: [completeTested],
    reviewer: [
      completeTested,
      tool(async ({ test }) => (await project.changes(test)) || "Nothing changed.", {
        name: "changes",
        description: "What changed in the file that a test is for, and in all the tests.",
        schema: z.object({ test: testFile }),
      }),
    ],
    lead: [
      createTask,
      tool(
        async ({ message }) => {
          const runs = await project.run();
          const failing = runs.filter((run) => !pass([run])).map(({ test }) => test);
          if (!approved) return settle("block", await askToCommit(board, runs, failing));
          const id = await project.commit(message, failing);
          const left = failing.map((test) => ` \`${test}\` still fails, so its file isn't in it.`);
          return settle(
            "complete",
            `${id ? `Committed as ${id}.` : "No changes."}${left.join("")}`,
          );
        },
        {
          name: "commit",
          description: "Commits what passes, and finishes the task. It asks the owner first.",
          schema: z.object({ message: z.string() }),
        },
      ),
      tool(
        async ({ result }) => {
          await commitAfter();
          return settle("complete", result);
        },
        {
          name: "complete",
          description: "Finishes the task.",
          schema: z.object({ result: z.string() }),
        },
      ),
    ],
  };
  return [...everyone, ...byRole[role]];
}

/** Says what fails before the owner decides, as unblocking the task commits the rest. */
async function askToCommit(board: Board, runs: TestRun[], failing: string[]): Promise<string> {
  if (failing.length === 0) return `${count(runs)}. Shall I commit the fixes? Unblock this if so.`;
  const { tasks } = await board.view({ messages: "FALSE", tasks: "t.status <> 'canceled'" });
  const fixes = failing.map((test) => {
    const fix = tasks.find(
      ({ channel, title, state }) =>
        channel === QUEUES.worker && title.includes(test) && state !== "completed",
    );
    return fix ? `wait for #${fix.task}` : `create the task \`Fix ${test}\``;
  });
  const names = failing.map((test) => `\`${test}\``).join(" and ");
  return `${count(runs)}, and ${names} still fails. Shall I commit the rest?

- **Yes:** unblock this. What fails stays as it is, and isn't committed.
- **Fix it first:** ${fixes.join(" and ")}, and unblock this after that.`;
}

export function pass(runs: TestRun[]): boolean {
  return runs.every(({ passed, failed }) => passed > 0 && failed.length === 0);
}
