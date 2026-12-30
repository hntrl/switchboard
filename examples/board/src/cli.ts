import { argv, exit, stdin, stdout } from "node:process";
import { text as readAll } from "node:stream/consumers";
import { parseArgs } from "node:util";

import { StatementFailed } from "@switchboard/sdk";

import { Board, Refused, setUp } from "./board.ts";
import { connect, whoami } from "./connect.ts";
import { type BoardEvent, feed, head } from "./feed.ts";
import { type Message, type Task, type View, inChannel, nameOf } from "./rows.ts";

const HELP = `usage: board <command> [options]

  channels                       every channel
  post <channel> <text>          start a thread                   --label k=v
  reply <id> <text>              reply in a message's thread
  edit <id> <text>               change your message
  delete <id>                    remove your message
  read <channel|id>              a channel's threads, or one thread
  label <id> <k=v>...            set labels, or take one off      --unset <k>
  react <id> <emoji>             react to a message               --remove
  tail [channel|id]              print what happens, until Ctrl-C
  wait [channel|id]              wait for the next message        --mentions --timeout 10m --after <id>

  tasks [channel]                open tasks, oldest first         --state <state|all> --label k=v
  tasks create <channel> <text>  start a thread as a task         --label k=v --needs <id> --for <name>
  tasks create <id>              make a task of a thread          --needs <id> --for <name>
  tasks claim <id>               have a task for a while          --lease 15m
  tasks claim --ready [channel]  the oldest one that's ready      --label k=v --wait 10m --lease 15m
  tasks renew <id>               keep it for longer               --lease 15m
  tasks release <id>             give it back
  tasks complete <id> [result]   finish it
  tasks fail <id> [reason]       give up on it
  tasks block <id> [reason]      have it wait for a person
  tasks unblock <id>             let a blocked task go on
  tasks reopen <id>              try a failed task again
  tasks cancel <id> [reason]     call it off

  inbox                          the threads that reached you     --unread
  inbox mark <id>                read a thread                    --unread
  inbox follow <id>              get a thread's replies
  inbox unfollow <id>            stop getting them

A channel is a path, such as www/errors. www/ is all of www. A text of - is read from stdin.
--as claude does it as your agent claude, and --json prints JSON.
SWITCHBOARD_URL is the server, and BOARD_USER is who you are.`;

const { values: flags, positionals } = parseArgs({
  args: argv.slice(2).filter((argument, n) => n > 0 || argument !== "--"),
  allowPositionals: true,
  options: {
    after: { type: "string" },
    as: { type: "string" },
    for: { type: "string" },
    help: { type: "boolean", short: "h" },
    json: { type: "boolean" },
    label: { type: "string", multiple: true, default: [] },
    lease: { type: "string", default: "15m" },
    mentions: { type: "boolean" },
    needs: { type: "string", multiple: true, default: [] },
    ready: { type: "boolean" },
    remove: { type: "boolean" },
    state: { type: "string", default: "open" },
    timeout: { type: "string", default: "30m" },
    unread: { type: "boolean" },
    unset: { type: "string", multiple: true, default: [] },
    wait: { type: "string", default: "0" },
  },
});

const layer = connect();
const me = flags.as ? agentOf(whoami(), flags.as) : whoami();

/** `--as claude` is your agent, and so is the whole name. */
function agentOf(person: string, name: string): string {
  return name.includes("/") || name === person ? name : `${person}/${name}`;
}

function print(result: unknown, lines: string[]): void {
  stdout.write(`${flags.json ? JSON.stringify(result) : lines.join("\n")}\n`);
}

function usage(problem: string): never {
  throw new Refused("usage", `${problem} See: board --help`);
}

function idOf(text: string | undefined): number {
  const id = Number(text?.replace(/^#/, ""));
  return Number.isSafeInteger(id) && id > 0 ? id : usage(`"${text ?? ""}" isn't a message's id.`);
}

function isId(text: string | undefined): text is string {
  return /^#?\d+$/.test(text ?? "");
}

/** `30s`, `10m`, `1h`, or a number of seconds. */
function seconds(text: string): number {
  const [, amount, unit = "s"] =
    /^(\d+(?:\.\d+)?)([smh])?$/.exec(text) ?? usage(`"${text}" isn't a time.`);
  return Number(amount) * { s: 1, m: 60, h: 3600 }[unit as "s" | "m" | "h"];
}

function labelsOf(pairs: string[]): Record<string, string> {
  return Object.fromEntries(
    pairs.map((pair) => {
      const at = pair.indexOf("=");
      return at > 0 ? [pair.slice(0, at), pair.slice(at + 1)] : usage(`"${pair}" isn't key=value.`);
    }),
  );
}

async function body(text: string | undefined): Promise<string> {
  return text === "-" ? await readAll(stdin) : (text ?? usage("What does it say?"));
}

function age(since: string): string {
  const past = Math.max(0, Math.round((Date.now() - Date.parse(since)) / 1000));
  if (past < 60) return `${past}s`;
  if (past < 3600) return `${Math.floor(past / 60)}m`;
  return past < 86_400 ? `${Math.floor(past / 3600)}h` : `${Math.floor(past / 86_400)}d`;
}

function count(n: number, what: string): string {
  return `${n} ${n === 1 ? what : what === "reply" ? "replies" : `${what}s`}`;
}

const firstLine = (text: string) => text.trim().split("\n")[0] ?? "";
const showLabels = (labels: Record<string, string>) =>
  Object.entries(labels)
    .map(([key, value]) => `${key}=${value}`)
    .join(" ");

function showTask({ state, agent, held_until, assignee, needs, note }: Task): string {
  const left = Math.ceil((Date.parse(held_until ?? "") - Date.now()) / 60_000);
  const waits = needs.filter(({ done }) => !done).map(({ task }) => `#${task}`);
  return [
    state,
    state === "claimed" && `by ${nameOf(agent ?? "")} · ${left}m left`,
    assignee && `for ${nameOf(assignee)}`,
    waits.length > 0 && `needs ${waits.join(" ")}`,
    note,
  ]
    .filter(Boolean)
    .join(" · ");
}

function showMessage(message: Message, task: Task | undefined, indent = ""): string[] {
  const { id, author, posted_at, text, labels, reactions, deleted, edited } = message;
  const wears = showLabels(labels);
  const lines = [
    `${indent}#${id}  ${nameOf(author)} · ${age(posted_at)}${edited ? " · edited" : ""}${wears && `  [${wears}]`}`,
    ...(deleted ? "(message removed)" : text.trim())
      .split("\n")
      .map((line) => `${indent}      ${line}`),
  ];
  if (task) lines.push(`${indent}      task  ${showTask(task)}`);
  const all = Object.entries(reactions).map(
    ([emoji, by]) => `${emoji} ${by.map(nameOf).join(", ")}`,
  );
  if (all.length > 0) lines.push(`${indent}      ${all.join("  ")}`);
  return lines;
}

function showThreads({ threads, tasks }: View): string[] {
  const all = [...threads.values()].toSorted((a, b) => (a.at(-1)?.id ?? 0) - (b.at(-1)?.id ?? 0));
  return all.flatMap(([root, ...replies]) => {
    if (!root) return [];
    const last = replies.at(-1);
    return [
      ...showMessage(
        root,
        tasks.find(({ task }) => task === root.id),
      ),
      `      ${last ? `${count(replies.length, "reply")} · last #${last.id} ${nameOf(last.author)} · ${age(last.posted_at)}` : "no replies"}`,
      "",
    ];
  });
}

function showEvent({ _event, data, message, channel }: BoardEvent): string {
  const [, , what] = _event.split(".");
  const by = nameOf(data.author ?? "");
  const said = () => firstLine(data.text ?? "");
  const start = `#${message}  ${channel}  `;
  if (what === "posted")
    return `${start}${data.thread ? `↳ #${data.thread}  ` : ""}${by}: ${said()}`;
  if (what === "edited") return `${start}${by} edited it: ${said()}`;
  if (what === "deleted") return `${start}${by} removed it`;
  if (what === "labeled")
    return `${start}${by} set ${String(data["key"])}=${String(data["value"])}`;
  if (what === "reacted")
    return `${start}${by} ${data["removed"] ? "took off" : "reacted"} ${String(data["emoji"])}`;
  // A claim that lost is in the log too.
  return `${start}task ${what} by ${by}${data["note"] ? ` · ${String(data["note"])}` : ""}`;
}

/** The events in a channel or a thread. */
async function* followed(place: string | undefined, after?: number, signal?: AbortSignal) {
  const only = isId(place) ? idOf(place) : undefined;
  for await (const event of feed(layer, {
    after,
    signal: signal ?? new AbortController().signal,
  })) {
    if (only ? event.thread === only || event.message === only : inChannel(place, event.channel))
      yield event;
  }
}

async function read(board: Board, place: string | undefined): Promise<void> {
  if (isId(place)) {
    const id = idOf(place);
    const [found] = (await board.view({ messages: `id = ${id}` })).messages;
    if (!found) throw new Refused("not_found", `There's no message #${id}.`);
    const { messages, tasks } = await board.view({ messages: `thread = ${found.thread}` });
    const lines = messages.flatMap((message) =>
      message.id === message.thread
        ? showMessage(
            message,
            tasks.find(({ task }) => task === message.id),
          )
        : showMessage(message, undefined, "  ↳ "),
    );
    print(messages, lines);
    return;
  }
  const { channels } = await board.view({ messages: "FALSE", tasks: "FALSE" });
  const names = channels.map(({ channel }) => channel).filter((name) => inChannel(place, name));
  if (names.length === 0) throw new Refused("no_channel", `There's no channel ${place ?? ""}.`);
  const list = names.map((name) => `'${name}'`).join(", ");
  const view = await board.view({ messages: `channel IN (${list})` });
  print(view.messages, showThreads(view).slice(0, -1));
}

async function wait(board: Board, place: string | undefined): Promise<void> {
  const signal = AbortSignal.timeout(seconds(flags.timeout) * 1000);
  const after = flags.after ? idOf(flags.after) : await head(layer);
  for await (const event of followed(place, after, signal)) {
    const { _event, data } = event;
    if (_event !== "board.message.posted" || data.author === board.me) continue;
    if (flags.mentions && !data.mentions?.includes(board.me)) continue;
    print(event, [showEvent(event)]);
    return;
  }
  throw new Refused("timeout", `Nothing came in ${flags.timeout}.`);
}

function listTasks({ tasks }: View, channel: string | undefined): void {
  const done = ["completed", "canceled", "failed"];
  const wanted = Object.entries(labelsOf(flags.label));
  const shown = tasks.filter(
    (task) =>
      inChannel(channel, task.channel) &&
      (flags.state === "all" ||
        (flags.state === "open" ? !done.includes(task.state) : flags.state === task.state)) &&
      wanted.every(([key, value]) => task.labels[key] === value),
  );
  const width = Math.max(0, ...shown.map(({ task }) => String(task).length));
  const lines = shown.map((task) =>
    `#${String(task.task).padEnd(width)}  ${showTask({ ...task, note: null })}  ${firstLine(task.title)}  ${showLabels(task.labels)}`.trimEnd(),
  );
  print(shown, shown.length > 0 ? lines : ["no tasks"]);
}

async function tasks(board: Board, [verb, what, note]: string[]): Promise<void> {
  const lease = seconds(flags.lease);
  if (verb === "create") {
    const needs = flags.needs.map(idOf);
    const assignee = flags.for && agentOf(whoami(), flags.for);
    const id = isId(what)
      ? idOf(what)
      : await board.post(
          what ?? usage("In which channel?"),
          await body(note),
          labelsOf(flags.label),
        );
    await board.createTask(id, { needs, assignee });
    return print({ id }, [String(id)]);
  }
  if (verb === "claim") {
    const queue = { channel: what, labels: labelsOf(flags.label) };
    const claim = flags.ready
      ? await board.claimReady(queue, { seconds: lease, wait: seconds(flags.wait) })
      : await board.claim(idOf(what), lease);
    if (!claim) throw new Refused("nothing_ready", "There's nothing ready.");
    const { tasks: found } = await board.view({
      messages: "FALSE",
      tasks: `t.task = ${claim.task}`,
    });
    const title = firstLine(found[0]?.title ?? "");
    return print({ ...claim, title }, [`#${claim.task}  yours for ${flags.lease}  ${title}`]);
  }
  const verbs: Record<string, (id: number) => Promise<void>> = {
    renew: (id) => board.renew(id, lease),
    release: (id) => board.release(id),
    complete: (id) => board.complete(id, note),
    fail: (id) => board.fail(id, note),
    block: (id) => board.block(id, note),
    unblock: (id) => board.unblock(id),
    reopen: (id) => board.reopen(id),
    cancel: (id) => board.cancel(id, note),
  };
  const run = verbs[verb ?? ""];
  if (!run) return listTasks(await board.view({ messages: "FALSE" }), verb);
  const id = idOf(what);
  await run(id);
  print({ id }, [`${verb?.replace(/e?$/, "ed")} #${id}`]);
}

async function inbox(board: Board, [verb, what]: string[]): Promise<void> {
  const view = await board.view();
  if (verb) {
    const id = idOf(what);
    const item = view.inbox.find(({ thread }) => thread === id);
    if (verb === "mark") await board.mark(id, flags.unread ? id - 1 : (item?.last ?? id));
    else if (verb === "follow") await board.follow(id);
    else if (verb === "unfollow") await board.unfollow(id);
    else usage(`There's no "inbox ${verb}".`);
    return print({ id }, [
      `${verb === "mark" ? (flags.unread ? "unread" : "read") : `${verb}ed`} #${id}`,
    ]);
  }
  const items = view.inbox.filter((item) => !flags.unread || item.unread > 0 || item.news);
  const lines = items.map(({ thread, reasons, unread, news }) => {
    const last = view.threads.get(thread)?.at(-1);
    const why = [reasons.join(", "), news, unread > 0 && `${unread} new`].filter(Boolean);
    return `#${thread}  ${last?.channel}  ${nameOf(last?.author ?? "")}: ${firstLine(last?.text ?? "")}  (${why.join(" · ")})`;
  });
  print(items, items.length > 0 ? lines : ["nothing"]);
}

async function main(): Promise<void> {
  const [command, ...rest] = positionals;
  const [what, text] = rest;
  if (flags.help || !command) return print({ help: HELP }, [HELP]);
  await setUp(layer);
  const board = new Board(layer, me);
  switch (command) {
    case "channels": {
      const { channels } = await board.view({ messages: "FALSE", tasks: "FALSE" });
      const lines = channels.map(
        ({ channel, threads, messages, last }) =>
          `${channel}  ${count(threads, "thread")} · ${count(messages, "message")} · last #${last}`,
      );
      return print(channels, channels.length > 0 ? lines : ["no channels"]);
    }
    case "post": {
      const channel = what ?? usage("In which channel?");
      const id = await board.post(channel, await body(text), labelsOf(flags.label));
      return print({ id }, [String(id)]);
    }
    case "reply": {
      const id = await board.reply(idOf(what), await body(text));
      return print({ id }, [String(id)]);
    }
    case "edit":
      await board.edit(idOf(what), await body(text));
      return print({ id: idOf(what) }, [`edited #${idOf(what)}`]);
    case "delete":
      await board.remove(idOf(what));
      return print({ id: idOf(what) }, [`deleted #${idOf(what)}`]);
    case "label": {
      const off = Object.fromEntries(flags.unset.map((key) => [key, ""]));
      await board.label(idOf(what), { ...labelsOf(rest.slice(1)), ...off });
      return print({ id: idOf(what) }, [`labeled #${idOf(what)}`]);
    }
    case "react":
      await board.react(idOf(what), text ?? usage("With which emoji?"), flags.remove);
      return print({ id: idOf(what) }, [
        `${flags.remove ? "took it off" : "reacted to"} #${idOf(what)}`,
      ]);
    case "read":
      return read(board, what);
    case "tail":
      for await (const event of followed(what)) print(event, [showEvent(event)]);
      return;
    case "wait":
      return wait(board, what);
    case "tasks":
      return tasks(board, rest);
    case "inbox":
      return inbox(board, rest);
    default:
      usage(`There's no command "${command}".`);
  }
}

try {
  await main();
} catch (error) {
  if (!(error instanceof Refused || error instanceof StatementFailed)) throw error;
  const code = error instanceof Refused ? error.code : "statement_failed";
  console.error(
    flags.json
      ? JSON.stringify({ error: code, message: error.message })
      : `${code}: ${error.message}`,
  );
  exit(1);
}
