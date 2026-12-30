import { Switchboard } from "@switchboard/sdk";
import { z } from "zod";

const RUNNING = `
  SELECT run_id, agent, parent_run_id, started_at
  FROM agent_runs
  WHERE status = 'running'
  ORDER BY started_at`;

const COUNTS = "SELECT status, count(*) AS n FROM agent_runs GROUP BY status";

const Run = z.object({
  run_id: z.string(),
  agent: z.string(),
  parent_run_id: z.string().nullable(),
  started_at: z.string(),
});
type Run = z.infer<typeof Run>;

const Count = z.object({ status: z.string(), n: z.number() });

const layer = new Switchboard(import.meta.env.VITE_SWITCHBOARD_URL);
const template = find<HTMLTemplateElement>("#card");
const cards = new Map<string, HTMLElement>();

function find<E extends Element>(selector: string, within: ParentNode = document): E {
  const element = within.querySelector<E>(selector);
  if (!element) throw new Error(`there's no ${selector}`);
  return element;
}

function createCard(run: Run, parent: Run | undefined): HTMLElement {
  const card = find<HTMLElement>("li", document.importNode(template.content, true));
  find("h2", card).textContent = run.agent;
  find(".parent", card).textContent = parent ? `for ${parent.agent}` : "";
  // As ISO 8601, which is what every browser can read.
  find<HTMLTimeElement>("time", card).dateTime = `${run.started_at.replace(" ", "T")}:00`;
  return card;
}

/** Leaves the cards that are already there alone, so only new ones animate. */
function showCards(runs: Run[]): void {
  const running = new Map(runs.map((run) => [run.run_id, run]));
  for (const [id, card] of cards) {
    if (running.has(id)) continue;
    card.remove();
    cards.delete(id);
  }
  for (const [id, run] of running) {
    if (cards.has(id)) continue;
    const card = createCard(run, running.get(run.parent_run_id ?? ""));
    cards.set(id, card);
    find("#cards").append(card);
  }
  showTimes();
}

/** The log only says when a run started, so how long that's been is up to the page. */
function showTimes(): void {
  for (const time of document.querySelectorAll("time")) {
    const seconds = Math.max(0, Math.floor((Date.now() - Date.parse(time.dateTime)) / 1000));
    time.textContent = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
  }
}

async function followRuns(): Promise<void> {
  for await (const rows of layer.live(RUNNING)) showCards(z.array(Run).parse(rows));
}

async function followCounts(): Promise<void> {
  for await (const rows of layer.live(COUNTS)) {
    const counts = new Map(rows.map((row) => Count.parse(row)).map(({ status, n }) => [status, n]));
    const count = (status: string) => String(counts.get(status) ?? 0);
    find("#count").textContent = count("running");
    find("#ended").textContent = `${count("succeeded")} succeeded, ${count("failed")} failed`;
  }
}

setInterval(showTimes, 1000);
await Promise.all([followRuns(), followCounts()]);
