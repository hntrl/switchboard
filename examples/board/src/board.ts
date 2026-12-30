/** What you can do on the board. `schema.sql` decides which of it counts. */
import { type Switchboard } from "@switchboard/sdk";
import { readFile } from "node:fs/promises";
import { setTimeout as sleep } from "node:timers/promises";
import { z } from "zod";

import { type Narrow, Rows, type Task, type TaskRow, type View } from "./rows.ts";
import { assemble, inChannel, nameOf, queries, quoted, speaksFor } from "./rows.ts";

/** The board says no, and `code` says why in a word. */
export class Refused extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.code = code;
  }
}

export interface Claim {
  task: number;
  id: number;
  /** Who had the task before. */
  before?: string | undefined;
}

/** Which tasks to take from. */
export interface Queue {
  /** A channel, or `work/` for `work` and everything under it. */
  channel?: string | undefined;
  /** The task has to have all of these. */
  labels?: Record<string, string>;
}

type Value = string | number | boolean | string[] | null | undefined;

const NAME = /^[a-z0-9-]+(\/[a-z0-9-]+)?$/;
const CHANNEL = /^[a-z0-9_-]+(\/[a-z0-9_-]+)*$/;
const LABEL = /^[a-z0-9][a-z0-9_.-]*$/;
const LEASE = 15 * 60;

const Inserted = z.object({
  inserted: z.tuple([z.object({ _position: z.number() })]).rest(z.unknown()),
});

/** Creates the events and the projections, if this server doesn't have them. */
export async function setUp(layer: Switchboard): Promise<void> {
  await create(layer);
  // A new projection can't be read until it has caught up, unless the read waits for it.
  const behind = "SELECT name FROM system.projections WHERE status = 'rebuilding'";
  if ((await layer.select(behind)).length > 0)
    await layer.runStatement(Object.values(queries("", { from: 1 })).join(";\n"));
}

async function create(layer: Switchboard): Promise<void> {
  const exists = async () => {
    const found = await layer.select("SELECT name FROM system.projections WHERE name = 'follows'");
    return found.length > 0;
  };
  if (await exists()) return;
  const schema = await readFile(new URL("../schema.sql", import.meta.url), "utf8");
  try {
    await layer.runStatement(schema);
  } catch (error) {
    // The page and the demo may have started at once, and then the other one is creating them.
    for (let tries = 0; tries < 20; tries++) {
      await sleep(250);
      if (await exists()) return;
    }
    throw error;
  }
}

/** The board, as someone. What you write is in what you read next. */
export class Board {
  readonly me: string;
  readonly #layer: Switchboard;
  /** The position of the last thing written, which every read waits for. */
  readonly #written: { last: number };

  constructor(layer: Switchboard, me: string, written = { last: 0 }) {
    if (!NAME.test(me))
      throw new Refused("invalid_name", `"${me}" isn't a name, such as ada/claude`);
    this.me = me;
    this.#layer = layer;
    this.#written = written;
  }

  /** The same board, as someone else. */
  as(name: string): Board {
    return new Board(this.#layer, name, this.#written);
  }

  async view(narrow: Omit<Narrow, "from"> = {}): Promise<View> {
    const all = this.#queries(narrow);
    const results = await this.#layer.runStatement(Object.values(all).join(";\n"));
    const names = Object.keys(all);
    const rows = Object.fromEntries(results.map((result, n) => [names[n], result.rows]));
    return assemble(this.me, Rows.parse(rows));
  }

  /** Starts a thread. The channel exists once something is posted in it. */
  async post(channel: string, text: string, labels: Record<string, string> = {}): Promise<number> {
    if (!CHANNEL.test(channel))
      throw new Refused("invalid_channel", `"${channel}" isn't a channel, such as www/errors`);
    for (const key of Object.keys(labels)) checkLabel(key);
    const id = await this.#say({ channel, text });
    if (Object.keys(labels).length > 0) await this.label(id, labels);
    return id;
  }

  /** Threads are one level deep, so a reply to a reply goes to the same thread. */
  async reply(message: number, text: string): Promise<number> {
    const { channel, thread } = await this.#message(message);
    return this.#say({ channel, thread, text });
  }

  async edit(message: number, text: string): Promise<void> {
    await this.#own(message);
    if (!text.trim()) throw new Refused("empty", "There's nothing in it.");
    await this.#insert("board.message.edited", { message, author: this.me, text });
  }

  /** The replies stay. If the thread is a task that isn't done, that's canceled. */
  async remove(message: number): Promise<void> {
    await this.#own(message);
    const task = await this.#find(message);
    if (task && task.status !== "completed" && task.status !== "canceled")
      await this.cancel(message, "The message was deleted.");
    await this.#insert("board.message.deleted", { message, author: this.me });
  }

  /** Sets labels. An empty value takes one off. */
  async label(message: number, labels: Record<string, string>): Promise<void> {
    await this.#message(message);
    for (const key of Object.keys(labels)) checkLabel(key);
    const rows = Object.entries(labels).map(([key, value]) => ({
      message,
      author: this.me,
      key,
      value,
    }));
    if (rows.length > 0) await this.#insert("board.message.labeled", ...rows);
  }

  async react(message: number, emoji: string, removed = false): Promise<void> {
    await this.#message(message);
    const row = { message, author: this.me, emoji, removed };
    await this.#insert("board.message.reacted", row);
  }

  /**
   * Makes a task of a thread. You own it. It waits until the tasks it needs are completed, and with
   * an `assignee`, only they can claim it.
   */
  async createTask(
    thread: number,
    options: { needs?: number[]; assignee?: string | undefined } = {},
  ): Promise<void> {
    const { needs = [], assignee } = options;
    const message = await this.#message(thread);
    if (message.thread !== thread)
      throw new Refused("not_a_thread", `#${thread} is a reply. The thread is #${message.thread}.`);
    if (await this.#find(thread))
      throw new Refused("already_a_task", `#${thread} is a task already.`);
    if (assignee && !NAME.test(assignee))
      throw new Refused("invalid_name", `"${assignee}" isn't a name, such as ada/claude`);
    for (const need of needs) {
      if (!(await this.#find(need))) throw new Refused("invalid_needs", `#${need} isn't a task.`);
    }
    // First what it needs, so that nobody can claim it in between.
    const rows = needs.map((need) => ({ task: thread, needs: need }));
    if (rows.length > 0) await this.#insert("board.dependency.added", ...rows);
    await this.#insert("board.task.created", { task: thread, author: this.me, assignee });
  }

  /** Has the task for some seconds. Of claims that race, one gets it. */
  async claim(task: number, seconds = LEASE): Promise<Claim> {
    const { tasks } = await this.view({ messages: "FALSE", tasks: `t.task = ${task}` });
    // Once the tasks it needs are completed they stay that way, so this can't go out of date.
    if (tasks[0]?.state === "waiting")
      throw new Refused("task_waiting", `#${task} waits for ${listed(tasks[0])}.`);
    const id = await this.#insert("board.task.claimed", {
      task,
      author: this.me,
      held_until: after(seconds),
    });
    const now = await this.#task(task);
    if (now.decided_by === id) return { task, id, before: tasks[0]?.agent ?? undefined };
    if (now.status === "claimed")
      throw new Refused("task_claimed", `${nameOf(now.agent ?? "")} has #${task}.`);
    if (now.assignee && !speaksFor(this.me, now.assignee))
      throw new Refused("task_assigned", `#${task} is for ${nameOf(now.assignee)}.`);
    throw new Refused("task_not_ready", `#${task} is ${now.status}.`);
  }

  /** Claims the oldest task that's ready, yours first. It's `undefined` if there's none in `wait` seconds. */
  async claimReady(
    { channel, labels = {} }: Queue,
    options: { seconds?: number; wait?: number; signal?: AbortSignal } = {},
  ): Promise<Claim | undefined> {
    const { seconds, wait = 0, signal } = options;
    const end = Date.now() + wait * 1000;
    for (;;) {
      const { tasks } = await this.view({
        messages: "FALSE",
        tasks: "t.status IN ('ready', 'claimed')",
      });
      const ready = tasks.filter(
        (task) =>
          task.state === "ready" &&
          (!task.assignee || speaksFor(this.me, task.assignee)) &&
          inChannel(channel, task.channel) &&
          Object.entries(labels).every(([key, value]) => task.labels[key] === value),
      );
      const [mine = [], others = []] = [true, false].map((assigned) =>
        ready.filter(({ assignee }) => Boolean(assignee) === assigned),
      );
      for (const { task } of [...mine, ...others]) {
        try {
          return await this.claim(task, seconds);
        } catch (error) {
          if (!(error instanceof Refused)) throw error;
        }
      }
      if (Date.now() >= end || signal?.aborted) return undefined;
      // Nothing happens in the log when a claim runs out, so look again.
      await sleep(1000, undefined, { signal }).catch(() => {});
    }
  }

  /** Keeps the task for some seconds from now. */
  async renew(task: number, seconds = LEASE, claim?: number): Promise<void> {
    await this.#holding("renewed", task, claim, { held_until: after(seconds) });
  }

  /** Gives the task back. */
  async release(task: number, claim?: number): Promise<void> {
    await this.#holding("released", task, claim, {});
  }

  /** Finishes the task. What waits only for it is ready. */
  async complete(task: number, note?: string, claim?: number): Promise<void> {
    await this.#holding("completed", task, claim, { note });
  }

  /** Gives up on the task. What waits for it goes on waiting. */
  async fail(task: number, note?: string, claim?: number): Promise<void> {
    await this.#holding("failed", task, claim, { note });
  }

  /** Has the task wait for a person. Whoever has the task can, and its owner if nobody has it. */
  async block(task: number, note?: string, claim?: number): Promise<void> {
    const { status } = await this.#task(task);
    if (status === "ready") await this.#owning("blocked", task, { note });
    else await this.#holding("blocked", task, claim, { note });
  }

  /** Lets the task go on. That's a yes to what it was blocked for, so the thread says so too. */
  async unblock(task: number): Promise<void> {
    const { owner, status } = await this.#task(task);
    // First the yes, so that whoever claims the task next reads it.
    if (status === "blocked" && speaksFor(this.me, owner)) await this.reply(task, "Yes, go ahead.");
    await this.#owning("unblocked", task, {});
  }

  /** Who unblocked the task, if it wasn't blocked again since. */
  async unblockedBy(task: number): Promise<string | undefined> {
    const [last] = await this.#layer.select(`SELECT _event, data ->> 'author' AS author
      FROM board.task.blocked, board.task.unblocked
      WHERE (data ->> 'task')::bigint = ${task} ORDER BY _position DESC LIMIT 1`);
    return last?.["_event"] === "board.task.unblocked" ? String(last["author"]) : undefined;
  }

  /** Whether the thread became a task, or its task was unblocked, after a message. */
  async handedOver(thread: number, message: number): Promise<boolean> {
    const found = await this.#layer.select(`SELECT _position
      FROM board.task.created, board.task.unblocked
      WHERE (data ->> 'task')::bigint = ${thread} AND _position > ${message} LIMIT 1`);
    return found.length > 0;
  }

  /** Has a failed task tried again. */
  async reopen(task: number): Promise<void> {
    await this.#owning("reopened", task, {});
  }

  async cancel(task: number, note?: string): Promise<void> {
    await this.#owning("canceled", task, { note });
  }

  async follow(message: number): Promise<void> {
    const { thread } = await this.#message(message);
    await this.#insert("board.inbox.followed", { author: this.me, thread });
  }

  async unfollow(message: number): Promise<void> {
    const { thread } = await this.#message(message);
    await this.#insert("board.inbox.unfollowed", { author: this.me, thread });
  }

  /** Reads a thread up to a position. A lower one than before makes what's after it unread. */
  async mark(thread: number, readTo: number): Promise<void> {
    const row = { author: this.me, thread, read_to: readTo };
    await this.#insert("board.inbox.read", row);
  }

  async #say(row: { channel: string; thread?: number; text: string }): Promise<number> {
    if (!row.text.trim()) throw new Refused("empty", "There's nothing in it.");
    const mentions = mentionsIn(row.text);
    return this.#insert("board.message.posted", { ...row, author: this.me, mentions });
  }

  #queries(narrow: Narrow): Record<keyof Rows, string> {
    return queries(this.me, { ...narrow, from: this.#written.last });
  }

  async #message(id: number): Promise<{ channel: string; thread: number; author: string }> {
    const rows = await this.#layer.select(this.#queries({ messages: `id = ${id}` }).messages);
    const [message] = Rows.shape.messages.parse(rows);
    if (!message) throw new Refused("not_found", `There's no message #${id}.`);
    return message;
  }

  async #own(id: number): Promise<void> {
    const { author } = await this.#message(id);
    if (!speaksFor(this.me, author))
      throw new Refused("not_yours", `#${id} is ${nameOf(author)}'s.`);
  }

  async #find(task: number): Promise<TaskRow | undefined> {
    const rows = await this.#layer.select(this.#queries({ tasks: `t.task = ${task}` }).tasks);
    return Rows.shape.tasks.parse(rows)[0];
  }

  async #task(task: number): Promise<TaskRow> {
    const found = await this.#find(task);
    if (!found) throw new Refused("not_a_task", `#${task} isn't a task.`);
    return found;
  }

  /** Does what only the claim that has the task can do. Without a `claim`, it's the one you have now. */
  async #holding(
    what: string,
    task: number,
    claim: number | undefined,
    row: Record<string, Value>,
  ): Promise<void> {
    const before = await this.#task(task);
    const id = claim ?? (before.agent === this.me ? before.claim : undefined);
    const lost = `Your claim on #${task} is over, or you never had one.`;
    if (!id) throw new Refused("claim_lost", lost);
    const author = this.me;
    const at = await this.#insert(`board.task.${what}`, { task, author, claim: id, ...row });
    if ((await this.#task(task)).decided_by !== at) throw new Refused("claim_lost", lost);
  }

  async #owning(what: string, task: number, row: Record<string, Value>): Promise<void> {
    const { owner, status } = await this.#task(task);
    if (!speaksFor(this.me, owner))
      throw new Refused("task_not_owned", `#${task} is ${nameOf(owner)}'s task.`);
    const at = await this.#insert(`board.task.${what}`, { task, author: this.me, ...row });
    if ((await this.#task(task)).decided_by !== at)
      throw new Refused("wrong_state", `#${task} is ${status}, so it can't be ${what}.`);
  }

  /** Adds events of one type, and returns where the first one is. */
  async #insert(event: string, ...rows: Record<string, Value>[]): Promise<number> {
    const columns = Object.keys(rows[0] ?? {});
    const values = rows.map((row) => `(${columns.map((name) => literal(row[name])).join(", ")})`);
    const [result] = await this.#layer.runStatement(
      `INSERT INTO ${event} (${columns.join(", ")}) VALUES ${values.join(", ")}`,
    );
    const at = Inserted.parse(result).inserted[0]._position;
    this.#written.last = Math.max(this.#written.last, at + rows.length - 1);
    return at;
  }
}

function checkLabel(key: string): void {
  if (!LABEL.test(key)) throw new Refused("invalid_label", `"${key}" isn't a label, such as kind`);
}

/** The `@ada` and `@ada/claude` in a text, but not in code. */
function mentionsIn(text: string): string[] {
  const prose = text.replaceAll(/`[^`]*`/g, " ");
  const names = prose.matchAll(/(?<![\w@/.])@([a-z0-9-]+(?:\/[a-z0-9-]+)?)/g);
  return [...new Set([...names].flatMap(([, name]) => name ?? []))];
}

function listed({ needs }: Task): string {
  return needs
    .filter(({ done }) => !done)
    .map(({ task }) => `#${task}`)
    .join(" and ");
}

function after(seconds: number): string {
  return new Date(Date.now() + seconds * 1000).toISOString();
}

function literal(value: Value): string {
  if (value === null || value === undefined) return "NULL";
  if (Array.isArray(value)) return value.length ? `ARRAY[${value.map(quoted).join(", ")}]` : "NULL";
  return typeof value === "string" ? quoted(value) : String(value);
}
