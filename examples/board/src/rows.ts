/** What the page and the commands read, and how they put it together. */
import { z } from "zod";

const Message = z.object({
  id: z.number(),
  /** The id of the message that started the thread, which is its own for that one. */
  thread: z.number(),
  channel: z.string(),
  author: z.string(),
  text: z.string(),
  edited: z.boolean(),
  deleted: z.boolean(),
  posted_at: z.string(),
});

const Task = z.object({
  /** The thread that the task is. */
  task: z.number(),
  channel: z.string(),
  title: z.string(),
  owner: z.string(),
  assignee: z.string().nullable(),
  created: z.number(),
  status: z.enum(["ready", "claimed", "blocked", "completed", "failed", "canceled"]),
  agent: z.string().nullable(),
  claim: z.number().nullable(),
  held_until: z.string().nullable(),
  /** What came of it, or why it's blocked, failed or canceled. */
  note: z.string().nullable(),
  /** The position of the last event that counted. */
  decided_by: z.number().nullable(),
});

const Label = z.object({ message: z.number(), key: z.string(), value: z.string() });
const Reaction = z.object({ message: z.number(), emoji: z.string(), author: z.string() });
const Channel = z.object({
  channel: z.string(),
  messages: z.number(),
  threads: z.number(),
  last: z.number(),
});
const Dependency = z.object({
  task: z.number(),
  needs: z.number(),
  status: z.string().nullable(),
  decided_by: z.number().nullable(),
});
const Follow = z.object({
  thread: z.number(),
  following: z.boolean().nullable(),
  since: z.number().nullable(),
  read_to: z.number(),
});
const Mention = z.object({ id: z.number(), thread: z.number() });

export const Rows = z.object({
  channels: z.array(Channel),
  messages: z.array(Message),
  labels: z.array(Label),
  reactions: z.array(Reaction),
  tasks: z.array(Task),
  dependencies: z.array(Dependency),
  follows: z.array(Follow),
  mentions: z.array(Mention),
});
export type Rows = z.infer<typeof Rows>;
export type TaskRow = z.infer<typeof Task>;

/** Which of it to read. */
export interface Narrow {
  /** Conditions on the messages and on the tasks, which are `t`. */
  messages?: string;
  tasks?: string;
  /** Waits until the reads have this position. */
  from?: number;
}

/** What someone sees on the board, by the name of its rows. The server gives at most 1000 of each. */
export function queries(me: string, options: Narrow = {}): Record<keyof Rows, string> {
  const { messages = "TRUE", tasks = "TRUE", from = 0 } = options;
  // A read that joins projections takes both as of the one that's behind, so each read has to wait.
  const wait = from > 0 ? `WITH (MIN_POSITION = ${from})` : "";
  return {
    channels: `SELECT ${columns(Channel)} FROM channels ${wait} ORDER BY channel`,
    messages: `SELECT ${columns(Message)} FROM messages ${wait}
      WHERE channel IS NOT NULL AND (${messages}) ORDER BY id DESC LIMIT 1000`,
    labels: `SELECT ${columns(Label)} FROM labels ${wait}
      WHERE value <> '' ORDER BY message DESC LIMIT 1000`,
    reactions: `SELECT ${columns(Reaction)} FROM reactions ${wait}
      WHERE NOT removed ORDER BY message DESC LIMIT 1000`,
    tasks: `SELECT t.task, m.channel, m.text AS title, t.owner, t.assignee, t.created, t.status,
        t.agent, t.claim, t.held_until, t.note, t.decided_by
      FROM tasks t JOIN messages m ON m.id = t.task ${wait}
      WHERE ${tasks} ORDER BY t.task DESC LIMIT 1000`,
    dependencies: `SELECT ${columns(Dependency)} FROM dependencies ${wait}
      ORDER BY task DESC LIMIT 1000`,
    follows: `SELECT ${columns(Follow)} FROM follows ${wait}
      WHERE author = ${quoted(me)} ORDER BY thread DESC LIMIT 1000`,
    mentions: `SELECT _position AS id, coalesce(thread, _position) AS thread
      FROM board.message.posted
      WHERE ${quoted(me)} = ANY(mentions) AND author <> ${quoted(me)}
      ORDER BY _position DESC LIMIT 1000`,
  };
}

function columns(row: z.ZodObject): string {
  return Object.keys(row.shape).join(", ");
}

export function quoted(text: string): string {
  return `'${text.replaceAll("'", "''")}'`;
}

export interface Need {
  task: number;
  done: boolean;
}

export type State = TaskRow["status"] | "waiting";

export interface Task extends Omit<TaskRow, "status"> {
  state: State;
  needs: Need[];
  /** The position at which the last task it needs was completed. */
  readied: number | undefined;
  labels: Record<string, string>;
}

export interface Message extends z.infer<typeof Message> {
  labels: Record<string, string>;
  /** Who reacted, by emoji. */
  reactions: Record<string, string[]>;
}

export interface View {
  channels: Rows["channels"];
  /** Oldest first. */
  messages: Message[];
  threads: Map<number, Message[]>;
  /** Oldest first. */
  tasks: Task[];
  inbox: Item[];
  /** The threads whose replies they get. */
  following: number[];
}

export function assemble(me: string, rows: Rows, now = Date.now()): View {
  const labels = new Map<number, Record<string, string>>();
  for (const { message, key, value } of rows.labels)
    labels.set(message, { ...labels.get(message), [key]: value });
  const reactions = new Map<number, Record<string, string[]>>();
  for (const { message, emoji, author } of rows.reactions) {
    const on = reactions.get(message) ?? {};
    reactions.set(message, { ...on, [emoji]: [...(on[emoji] ?? []), author] });
  }
  const messages = rows.messages.toReversed().map((message) => ({
    ...message,
    labels: message.deleted ? {} : (labels.get(message.id) ?? {}),
    reactions: message.deleted ? {} : (reactions.get(message.id) ?? {}),
  }));
  const needs = Map.groupBy(rows.dependencies, ({ task }) => task);
  const tasks = rows.tasks.toReversed().map(({ status, ...task }): Task => {
    const on = needs.get(task.task) ?? [];
    const waits = on.some((need) => need.status !== "completed");
    return {
      ...task,
      state: stateOf(status, task.held_until, waits, now),
      needs: on.map((need) => ({ task: need.needs, done: need.status === "completed" })),
      readied: waits ? undefined : on.reduce<number | undefined>(latest, undefined),
      labels: labels.get(task.task) ?? {},
    };
  });
  const threads = Map.groupBy(messages, ({ thread }) => thread);
  return {
    channels: rows.channels,
    messages,
    threads,
    tasks,
    inbox: inboxOf(me, rows, threads, tasks),
    following: rows.follows.filter(({ following }) => following).map(({ thread }) => thread),
  };
}

function latest(last: number | undefined, { decided_by }: { decided_by: number | null }): number {
  return Math.max(last ?? 0, decided_by ?? 0);
}

/** Nothing is added to the log when a claim runs out, so whoever reads the task watches the time. */
function stateOf(
  status: TaskRow["status"],
  heldUntil: string | null,
  waits: boolean,
  now: number,
): State {
  const free = status === "ready" || (status === "claimed" && Date.parse(heldUntil ?? "") <= now);
  if (!free) return status;
  return waits ? "waiting" : "ready";
}

export type Reason = "mention" | "task" | "thread";

/** A thread that reached someone. */
export interface Item {
  thread: number;
  reasons: Reason[];
  /** How many messages they haven't read. */
  unread: number;
  /** What its task did since they read it. */
  news: "assigned" | "ready" | undefined;
  /** They've read the thread up to here. */
  readTo: number;
  /** The position of the last thing that reached them. */
  last: number;
  /** Whether they get the replies that don't mention them too. */
  following: boolean;
}

/** What reached someone, the last to change first. */
function inboxOf(me: string, rows: Rows, threads: View["threads"], tasks: Task[]): Item[] {
  const follows = new Map(rows.follows.map((follow) => [follow.thread, follow]));
  const mentions = Map.groupBy(rows.mentions, ({ thread }) => thread);
  const assigned = new Map(
    tasks
      .filter(({ assignee, owner }) => assignee === me && owner !== me)
      .map((task) => [task.task, task]),
  );
  const reached = new Set([...follows.keys(), ...mentions.keys(), ...assigned.keys()]);
  const items = [...reached].flatMap((thread): Item[] => {
    const follow = follows.get(thread);
    const named = new Set(mentions.get(thread)?.map(({ id }) => id));
    const task = assigned.get(thread);
    const readTo = follow?.read_to ?? 0;
    // A mention follows the thread too, unless they've said that they don't want to.
    const following = follow?.following ?? named.size > 0;
    const since = Math.min(follow?.since ?? Infinity, ...named);
    const arrived = (threads.get(thread) ?? []).filter(
      ({ id, author, deleted }) =>
        author !== me && !deleted && (named.has(id) || (following && id >= since)),
    );
    if (arrived.length === 0 && !task) return [];
    const reasons: Reason[] = [];
    if (named.size > 0) reasons.push("mention");
    if (task) reasons.push("task");
    if (following && arrived.some(({ id }) => !named.has(id))) reasons.push("thread");
    return [
      {
        thread,
        reasons,
        unread: arrived.filter(({ id }) => id > readTo).length,
        news: task && newsOf(task, readTo),
        readTo,
        last: Math.max(arrived.at(-1)?.id ?? 0, task?.created ?? 0, task?.readied ?? 0),
        following,
      },
    ];
  });
  return items.toSorted((a, b) => b.last - a.last);
}

function newsOf({ readied = 0, created }: Task, readTo: number): Item["news"] {
  if (readied > Math.max(readTo, created)) return "ready";
  return created > readTo ? "assigned" : undefined;
}

/** `ada/claude` is Ada's agent, so it reads as "claude via ada". */
export function nameOf(author: string): string {
  const [person, agent] = author.split("/");
  return agent ? `${agent} via ${person}` : author;
}

/** Whether an author is someone, or one of their agents. */
export function speaksFor(me: string, author: string): boolean {
  return author === me || author.startsWith(`${me}/`);
}

/** `www/` is `www` and every channel under it. */
export function inChannel(filter: string | undefined, channel: string): boolean {
  if (!filter) return true;
  return filter.endsWith("/")
    ? channel === filter.slice(0, -1) || channel.startsWith(filter)
    : channel === filter;
}
