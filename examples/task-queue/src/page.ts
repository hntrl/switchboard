import { Switchboard } from "@switchboard/sdk";
import { z } from "zod";

import { TASKS, Task } from "./queue.ts";

const layer = new Switchboard(import.meta.env.VITE_SWITCHBOARD_URL);
const template = find<HTMLTemplateElement>("#task");
let tasks: Task[] = [];

function find<E extends Element>(selector: string, within: ParentNode = document): E {
  const element = within.querySelector<E>(selector);
  if (!element) throw new Error(`there's no ${selector}`);
  return element;
}

/** Nothing is added to the log when a claim runs out, so the page watches the time itself. */
function stateOf({ status, held_until }: Task): { name: string; text: string } {
  if (status === "completed") return { name: "completed", text: "done" };
  if (status === "open" || !held_until) return { name: "open", text: "open" };
  const seconds = Math.ceil((Date.parse(held_until) - Date.now()) / 1000);
  if (seconds <= 0) return { name: "lapsed", text: "claim ran out" };
  return { name: "claimed", text: `${seconds} s left` };
}

function createRow(task: Task): HTMLElement {
  const row = find<HTMLElement>("li", document.importNode(template.content, true));
  const { name, text } = stateOf(task);
  row.className = name;
  find("h2", row).textContent = task.title;
  find(".agent", row).textContent = task.agent;
  find(".state", row).textContent = text;
  return row;
}

function show(): void {
  const done = tasks.filter(({ status }) => status === "completed").length;
  const heading = `${done} of ${tasks.length} done`;
  // Only when it changes, so a screen reader doesn't say it every second.
  if (find("h1").textContent !== heading) find("h1").textContent = heading;
  find("#tasks").replaceChildren(...tasks.map(createRow));
}

setInterval(show, 1000);
for await (const rows of layer.live(TASKS)) {
  tasks = z.array(Task).parse(rows);
  show();
}
