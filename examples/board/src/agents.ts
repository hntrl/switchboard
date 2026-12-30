/** Deep agents that take tasks from the board, and work on the sample project. */
import { HumanMessage } from "@langchain/core/messages";
import type { BaseChatModel } from "@langchain/core/language_models/chat_models";
import { type StructuredToolInterface, tool } from "@langchain/core/tools";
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
outcome, or fail with the reason if you can't do it. Do only what the task says. The code is in /src,
and the tests of /src/cart.js are in cart.test.js, which is /test/cart.test.js.`;

const ROLES: Record<Role, string> = {
  lead: `You're the lead. You never change code yourself.
If your task is a goal, run all the tests, and call create_task once for each file that needs work.
Start its text with one line that says what's wrong, as in "Fix cart.test.js: an empty cart costs
nothing". Then name the file it may change and the tests that have to pass, as whoever takes it knows
nothing else. Each one gets a review too, so don't create those. Then complete your task.
If your task is to commit, run all the tests, and call ask to find out from the owner if you should.
Once the thread has your question and the task is yours again, the answer is yes: commit, and complete
the task with the commit's id.`,
  worker: `You fix one thing. Run its tests, read the code, find the cause, and change as little as you
can. Never change a test to make it pass. Run the tests again before you complete the task.`,
  reviewer: `You check a fix that someone else made. Look at what changed, run the tests on the original
code and on the changed code, and look for a case that the fix gets wrong. Complete the task if the
fix is right. Fail it, and say what to change, if it isn't or if a test was changed.`,
};

export interface Shop {
  board: Board;
  project: Project;
  /** Who the lead asks. */
  owner: string;
  /** Seconds that a claim lasts. It's renewed three times in that. */
  lease: number;
}

/** Works on one task until it's settled. If `signal` aborts, it just stops, as in a crash. */
export async function work(
  { board, project, owner, lease }: Shop,
  role: Role,
  { task, id }: Claim,
  model: BaseChatModel,
  signal: AbortSignal,
): Promise<void> {
  const lost = new AbortController();
  const renewing = setInterval(
    () => {
      board.renew(task, lease, id).catch((error: unknown) => {
        if (error instanceof Refused) lost.abort();
      });
    },
    (lease * 1000) / 3,
  );
  let settled = false;
  /** Ends the task, or gives it to its owner. After this the claim is over. */
  const settle = async (how: "complete" | "fail" | "block", note: string) => {
    clearInterval(renewing);
    await board[how](task, note, id);
    settled = true;
    return "That's all. The task isn't yours anymore.";
  };
  try {
    const { threads } = await board.view({ messages: `thread = ${task}` });
    const [root, ...replies] = threads.get(task) ?? [];
    const before = replies.findLast(({ author }) => author.includes("/") && author !== board.me);
    if (before) await board.reply(task, `Taking over from ${nameOf(before.author)}.`);
    const log = replies.map(({ author, text }) => `${nameOf(author)}: ${text}`).join("\n");
    const agent = createDeepAgent({
      model,
      name: role,
      systemPrompt: `${RULES}\n\n${ROLES[role]}`,
      backend: new FilesystemBackend({ rootDir: project.dir, virtualMode: true }),
      tools: toolsOf(role, { board, project, owner, task, settle }),
    });
    const about = `Task #${task}: ${root?.text}${log && `\n\nThe thread so far:\n${log}`}`;
    await agent.invoke(
      { messages: [new HumanMessage(about)] },
      { signal: AbortSignal.any([signal, lost.signal]), recursionLimit: 100 },
    );
    if (!settled) await settle("fail", "The agent stopped without a result.");
  } catch (error) {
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

interface Work extends Omit<Shop, "lease"> {
  task: number;
  settle: (how: "complete" | "fail" | "block", note: string) => Promise<string>;
}

function toolsOf(role: Role, { board, project, owner, task, settle }: Work) {
  const testFile = z.string().describe("Such as cart.test.js");
  const reviews: number[] = [];

  const everyone = [
    tool(
      async ({ test, original }) => JSON.stringify(await project.run(test, original).catch(String)),
      {
        name: "run_tests",
        description: "Runs one file of tests, or all of them.",
        schema: z.object({
          test: testFile.optional(),
          original: z.boolean().optional().describe("Run them on the code from before any change"),
        }),
      },
    ),
    tool(async ({ text }) => `It's #${await board.reply(task, text)}.`, {
      name: "reply",
      description: "Writes in the task's thread.",
      schema: z.object({ text: z.string().describe("Markdown") }),
    }),
    tool(({ reason }) => settle("fail", reason), {
      name: "fail",
      description: "Gives up on the task.",
      schema: z.object({ reason: z.string() }),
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
      tool(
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
      ),
      tool(
        async ({ question }) => {
          await board.reply(task, `@${owner} ${question} Unblock this task if so.`);
          return settle("block", question);
        },
        {
          name: "ask",
          description: "Asks the owner for a yes. The task waits for it.",
          schema: z.object({ question: z.string() }),
        },
      ),
      tool(async ({ message }) => `Committed as ${await project.commit(message)}.`, {
        name: "commit",
        description: "Commits the changes.",
        schema: z.object({ message: z.string() }),
      }),
      tool(
        async ({ result }) => {
          if (reviews.length > 0) {
            const commit = await board.post(QUEUES.lead, "Commit the fixes, once they're reviewed");
            await board.createTask(commit, { needs: reviews });
          }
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

export function pass(runs: TestRun[]): boolean {
  return runs.every(({ passed, failed }) => passed > 0 && failed.length === 0);
}
