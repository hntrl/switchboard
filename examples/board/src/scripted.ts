/**
 * A model that's a script, so the agents run without a key. Their fixes were written beforehand.
 * Everything else is as with a real model: the tools change files, run tests and use the board.
 */
import { setTimeout as sleep } from "node:timers/promises";

import {
  BaseChatModel,
  type BaseChatModelCallOptions,
} from "@langchain/core/language_models/chat_models";
import { AIMessage, type BaseMessage, HumanMessage, ToolMessage } from "@langchain/core/messages";
import type { ChatResult } from "@langchain/core/outputs";

import { type Role, pass } from "./agents.ts";
import { type TestRun, count } from "./project.ts";

interface Fix {
  cause: string;
  from: string;
  to: string;
}

/** What it says to a person, as it can't have a conversation. */
export const SCRIPTED_ANSWER = `I'm scripted, so I can't talk about this. Here's what works:

- To have one of the shop's bugs fixed, create a task such as \`Fix initials.test.js\`.
- If a task is blocked, unblock it to say yes.

For real answers, start the demo with \`--model\`, as the guide says.`;

const FIXES: Record<string, Fix> = {
  cart: {
    cause: "`reduce` has no first value, so it throws when there's nothing to add up.",
    from: "(a, b) => a + b)",
    to: "(a, b) => a + b, 0)",
  },
  coupon: {
    cause: "The last day is left out, because it compares with `<`.",
    from: "day < coupon.until",
    to: "day <= coupon.until",
  },
  initials: {
    cause: "Two spaces in a row make an empty name, and that has no first letter.",
    from: 'name\n    .split(" ")',
    to: "name\n    .trim()\n    .split(/\\s+/)",
  },
  pages: {
    cause: "It rounds down, so the last page is lost unless it's full.",
    from: "Math.floor",
    to: "Math.ceil",
  },
  price: {
    cause: "Dividing drops the zeros, so `500` is `$5`.",
    from: "${cents / 100}",
    to: "${(cents / 100).toFixed(2)}",
  },
  slug: {
    cause: "`replace` with a string only replaces the first space.",
    from: ".replace(",
    to: ".replaceAll(",
  },
  stock: {
    cause: "It sorts text, and `10` comes before `9` in that.",
    from: "    .map(({ name, left }) => `${left} ${name}`)\n    .toSorted()",
    to: "    .toSorted((a, b) => a.left - b.left)\n    .map(({ name, left }) => `${left} ${name}`)",
  },
};

/** The next tool to call, given what the ones before it returned. The last one ends the task. */
type Step = [tool: string, args: Record<string, unknown>] | undefined;

const SCRIPTS: Record<Role, (about: string, results: string[]) => Step> = {
  worker(about, results) {
    const file = Object.keys(FIXES).find((name) => about.includes(`${name}.`));
    if (!file) {
      const known = Object.keys(FIXES).map((name) => `\`${name}.js\``);
      const reason = `I'm scripted, so I can only fix the bugs in ${known.join(", ")}.`;
      return ["ask", { question: reason }];
    }
    const { cause, from, to } = FIXES[file] as Fix;
    const test = `${file}.test.js`;
    const path = `/src/${file}.js`;
    if (results[0] && pass(runs(results[0])))
      return ["complete", { test, result: "They passed already." }];
    const name = results[0] && runs(results[0])[0]?.failed[0]?.name;
    const steps: Step[] = [
      ["run_tests", { test }],
      ["reply", { text: `Reproduced it: "${name}" fails.` }],
      ["read_file", { file_path: path }],
      ["reply", { text: cause }],
      ["edit_file", { file_path: path, old_string: from, new_string: to }],
      ["run_tests", { test }],
      ["complete", { test, result: `Changed \`src/${file}.js\`.` }],
    ];
    return steps[results.length];
  },

  reviewer(about, results) {
    const test = /[\w-]+\.test\.js/.exec(about)?.[0] ?? "";
    const [changes = "", before = "[]", after = "[]"] = results;
    const [was, is] = [runs(before), runs(after)];
    const good =
      !changes.includes("a/test/") && changes.includes("a/src/") && !pass(was) && pass(is);
    const numbers = `Before the fix ${count(was)}, and now ${count(is)}.`;
    const steps: Step[] = [
      ["changes", { test }],
      ["run_tests", { test, original: true }],
      ["run_tests", { test }],
      ["reply", { text: `${numbers}\n\n\`\`\`diff\n${lines(changes)}\n\`\`\`` }],
      good
        ? ["complete", { test, result: "Approved." }]
        : ["ask", { question: `The fix isn't right. ${numbers}` }],
    ];
    return steps[results.length];
  },

  lead(about, results) {
    if (about.includes("Commit the fixes")) return ["commit", { message: "Fix the shop's bugs" }];
    if (!about.includes("tests to pass"))
      return ["ask", { question: "I'm scripted, so I only plan the fixes that I started with." }];
    if (results.length === 0) return ["run_tests", {}];
    const all = runs(results[0] ?? "[]");
    const failing = all.filter(({ failed }) => failed.length > 0);
    const mine = failing.filter(({ test }) => !about.includes(test));
    const steps: Step[] = [
      ...mine.map(({ test, failed }): Step => {
        const file = `src/${test.replace(".test", "")}`;
        const text = `Fix ${test}: ${failed[0]?.name}\n\nChange only \`${file}\`. It's done when \`${test}\` passes.`;
        return ["create_task", { test, text }];
      }),
      ["complete", { result: `${count(all)}, and ${mine.length} of the bugs are tasks now.` }],
    ];
    return steps[results.length - 1];
  },
};

const runs = (result: string): TestRun[] => JSON.parse(result);

/** The lines of a diff that were taken out or added. */
const lines = (diff: string) => (diff.match(/^[+-](?![+-]{2}).*$/gm) ?? []).join("\n");

export class ScriptedModel extends BaseChatModel {
  readonly #role: Role;
  readonly #pace: number;

  /** `pace` is how many seconds it seems to think for. */
  constructor(role: Role, pace: number) {
    super({});
    this.#role = role;
    this.#pace = pace;
  }

  _llmType(): string {
    return "scripted";
  }

  override bindTools(): this {
    return this;
  }

  async _generate(messages: BaseMessage[], options: BaseChatModelCallOptions): Promise<ChatResult> {
    const about = messages.find((message) => HumanMessage.isInstance(message))?.text ?? "";
    const results = messages.filter((message) => ToolMessage.isInstance(message));
    const step = SCRIPTS[this.#role](
      about,
      results.map(({ text }) => text),
    );
    if (step) await sleep(this.#pace * 1000, undefined, { signal: options.signal });
    const calls = step ? [{ name: step[0], args: step[1], id: `call-${results.length}` }] : [];
    const message = new AIMessage({ content: step ? "" : "Done.", tool_calls: calls });
    return { generations: [{ text: message.text, message }] };
  }
}
