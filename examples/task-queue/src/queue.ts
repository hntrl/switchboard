/** What an agent does with the queue. `schema.sql` decides which of it counts. */
import type { Switchboard } from "@switchboard/sdk";
import { z } from "zod";

export const Task = z.object({
  task: z.string(),
  title: z.string(),
  status: z.enum(["open", "claimed", "completed"]),
  agent: z.string().nullable(),
  /** The claim that has the task, or had it when the task was completed. */
  claim: z.number().nullable(),
  held_until: z.string().nullable(),
  /** The position of the last event that counted. */
  decided_by: z.number().nullable(),
});
export type Task = z.infer<typeof Task>;

const COLUMNS = Object.keys(Task.shape).join(", ");

/** Every task, in the order they were added. */
export const TASKS = `SELECT ${COLUMNS} FROM tasks ORDER BY added`;

export interface Claim {
  task: string;
  id: number;
}

const Inserted = z.object({ inserted: z.tuple([z.object({ _position: z.number() })]) });

export async function addTask(layer: Switchboard, title: string): Promise<string> {
  const task = crypto.randomUUID();
  await insert(layer, "board.task.added", { task, title });
  return task;
}

/** The tasks nobody has: the open ones, and the ones whose claim has run out. */
export async function available(layer: Switchboard): Promise<Task[]> {
  const rows = await layer.select(`
    SELECT ${COLUMNS} FROM tasks
    WHERE status = 'open' OR (status = 'claimed' AND held_until <= ${quoted(after(0))})
    ORDER BY added`);
  return z.array(Task).parse(rows);
}

/** Asks for a task for some seconds. It's `undefined` if another agent has it. */
export async function claim(
  layer: Switchboard,
  task: string,
  agent: string,
  seconds: number,
): Promise<Claim | undefined> {
  const id = await insert(layer, "board.task.claimed", { task, agent, held_until: after(seconds) });
  return (await counted(layer, task, id)) ? { task, id } : undefined;
}

/** Keeps a claim for some seconds from now. It's `false` if the claim had run out. */
export async function renew(layer: Switchboard, claim: Claim, seconds: number): Promise<boolean> {
  const { task, id } = claim;
  const row = { task, claim: id, held_until: after(seconds) };
  return counted(layer, task, await insert(layer, "board.task.renewed", row));
}

/** Marks a claimed task as done. It's `false` if the claim had run out. */
export async function complete(layer: Switchboard, { task, id }: Claim): Promise<boolean> {
  return counted(layer, task, await insert(layer, "board.task.completed", { task, claim: id }));
}

/** Reads the task once the projection has the event, to see if that's the one it went by. */
async function counted(layer: Switchboard, task: string, position: number): Promise<boolean> {
  const [row] = await layer.select(
    `SELECT decided_by FROM tasks WITH (MIN_POSITION = ${position}) WHERE task = ${quoted(task)}`,
  );
  return row?.decided_by === position;
}

/** Adds an event, and returns where it is in the log. */
async function insert(
  layer: Switchboard,
  event: string,
  row: Record<string, string | number>,
): Promise<number> {
  const values = Object.values(row).map((value) =>
    typeof value === "string" ? quoted(value) : value,
  );
  const [result] = await layer.runStatement(
    `INSERT INTO ${event} (${Object.keys(row).join(", ")}) VALUES (${values.join(", ")})`,
  );
  return Inserted.parse(result).inserted[0]._position;
}

function after(seconds: number): string {
  return new Date(Date.now() + seconds * 1000).toISOString();
}

function quoted(text: string): string {
  return `'${text.replaceAll("'", "''")}'`;
}
