import { type ReactNode, useLayoutEffect, useRef, useState } from "react";

import { type Message, type Reason, type State, type Task, nameOf } from "../rows.ts";
import { Composer } from "./composer.tsx";
import { MessageRow } from "./message.tsx";
import { age, clock, openThread, plain, plural, useStore } from "./store.ts";

export function Header({
  title,
  about,
  children,
}: {
  title: string;
  about?: string;
  children?: ReactNode;
}) {
  const { live } = useStore();
  return (
    <header className="bar">
      <h1>{title}</h1>
      <span className="grow about">{about}</span>
      {children ?? (
        <span className={`live ${live ? "on" : ""}`}>{live ? "live" : "reconnecting"}</span>
      )}
    </header>
  );
}

/** Stays at the bottom while messages come in, unless you've scrolled up. */
export function Feed({ last, children }: { last: number | undefined; children: ReactNode }) {
  const feed = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  useLayoutEffect(() => {
    if (pinned.current && feed.current) feed.current.scrollTop = feed.current.scrollHeight;
  }, [last, children]);
  return (
    <div
      ref={feed}
      className="scroll feed"
      onScroll={({ currentTarget: { scrollHeight, scrollTop, clientHeight } }) => {
        pinned.current = scrollHeight - scrollTop - clientHeight < 48;
      }}
    >
      <div>{children}</div>
    </div>
  );
}

const dayOf = (message: Message) => new Date(message.posted_at).toDateString();

function Days({ messages, row }: { messages: Message[]; row: (message: Message) => ReactNode }) {
  const { now } = useStore();
  return messages.map((message, n) => {
    const day = dayOf(message);
    const before = messages[n - 1];
    return (
      <div key={message.id}>
        {(!before || dayOf(before) !== day) && (
          <p className="rule">{day === new Date(now).toDateString() ? "today" : day}</p>
        )}
        {row(message)}
      </div>
    );
  });
}

/** Every message, in the order they were written. */
export function Activity() {
  const { messages } = useStore();
  return (
    <main>
      <Header title="activity" about="the latest across every channel" />
      <Feed last={messages.at(-1)?.id}>
        {messages.length === 0 && (
          <p className="empty">Nothing yet. Start a thread, or run the demo.</p>
        )}
        <Days messages={messages} row={(message) => <MessageRow message={message} where />} />
      </Feed>
      <Composer />
    </main>
  );
}

/** A channel's threads, with the latest reply at the end. */
export function Channel({ channel }: { channel: string }) {
  const { threads, channels, now } = useStore();
  const found = [...threads.values()]
    .filter(([root]) => root?.channel === channel)
    .toSorted((a, b) => (a.at(-1)?.id ?? 0) - (b.at(-1)?.id ?? 0));
  const roots = found.flatMap(([root]) => root ?? []);
  const known = channels.find((one) => one.channel === channel);
  const about =
    known && `${plural(known.threads, "thread")} · ${plural(known.messages, "message")}`;
  const summary = (id: number) => {
    const [, ...replies] = threads.get(id) ?? [];
    const last = replies.at(-1);
    if (!last) return undefined;
    const by = `${nameOf(last.author)} ${age(last.posted_at, now)}`;
    return `${plural(replies.length, "reply", "replies")} · last ${by}`;
  };
  return (
    <main>
      <Header title={`#${channel}`} {...(about && { about })} />
      <Feed last={known?.last}>
        <Days
          messages={roots}
          row={(message) => {
            const replies = summary(message.id);
            return <MessageRow message={message} {...(replies && { summary: replies })} />;
          }}
        />
      </Feed>
      <Composer channel={channel} />
    </main>
  );
}

/** What needs you comes first, then what's going on, what's next and what's over. */
const STATES: State[] = [
  "blocked",
  "failed",
  "claimed",
  "ready",
  "waiting",
  "completed",
  "canceled",
];
const OVER = new Set<State>(["completed", "failed", "canceled"]);

/** The queue: the tasks by state, in the order that they're taken. */
export function Tasks({ selected }: { selected: number | undefined }) {
  const { tasks } = useStore();
  const byState = Map.groupBy(tasks, ({ state }) => state);
  const queues = Map.groupBy(tasks, ({ channel }) => channel);
  const [busiest] = [...queues].toSorted(([, a], [, b]) => b.length - a.length);
  return (
    <main>
      <Header title="tasks" about="agents take the oldest one that's ready" />
      <div className="scroll">
        {tasks.length === 0 && <p className="empty">No tasks yet. Create one, or run the demo.</p>}
        {STATES.map((state) => {
          const found = byState.get(state) ?? [];
          if (found.length === 0) return undefined;
          const shown = OVER.has(state)
            ? found.toSorted((a, b) => (b.decided_by ?? 0) - (a.decided_by ?? 0))
            : found;
          return (
            <section key={state}>
              <h2 className="rule">
                <span className={`state ${state}`}>{state}</span> {found.length}
              </h2>
              {shown.map((task) => (
                <TaskRow key={task.task} task={task} current={task.task === selected} />
              ))}
            </section>
          );
        })}
      </div>
      <Composer asTask {...(busiest && { suggested: busiest[0] })} />
    </main>
  );
}

function TaskRow({ task, current }: { task: Task; current: boolean }) {
  const { threads, now } = useStore();
  const { state, agent, needs, note, held_until, assignee } = task;
  const [, ...replies] = threads.get(task.task) ?? [];
  const said = replies.findLast(({ author, deleted }) => author === agent && !deleted)?.text;
  const waits = needs.filter(({ done }) => !done).map((need) => `#${need.task}`);
  const about = {
    waiting: undefined,
    ready: assignee && `for ${nameOf(assignee)}`,
    claimed: said && plain(said),
    blocked: note,
    completed: note,
    failed: note,
    canceled: note,
  }[state];
  const who = state === "claimed" || state === "completed" || state === "failed";
  return (
    <button className="row task" aria-current={current} onClick={() => openThread(task.task)}>
      <span className="id">#{task.task}</span>
      <span className="grow">
        <span className="title">{plain(task.title)}</span>
        {about && <span className="about">{plain(about)}</span>}
      </span>
      {who && agent && <span className="holder">{nameOf(agent)}</span>}
      {state === "waiting" && <span className="holder">needs {waits.join(", ")}</span>}
      {state === "claimed" && <span className="clock">{clock(held_until, now)} left</span>}
    </button>
  );
}

const REASONS: Record<Reason, string> = {
  mention: "mentions you",
  task: "your task",
  thread: "a thread you follow",
};

export function Inbox({ selected }: { selected: number | undefined }) {
  const { inbox, threads, now, me } = useStore();
  const [unreadOnly, setUnreadOnly] = useState(false);
  const items = inbox.filter(
    (item) => !unreadOnly || item.unread > 0 || item.news || item.thread === selected,
  );
  return (
    <main>
      <Header title="inbox" about={`what reached ${nameOf(me)}`} />
      <div className="tabs">
        <button aria-pressed={!unreadOnly} onClick={() => setUnreadOnly(false)}>
          all
        </button>
        <button aria-pressed={unreadOnly} onClick={() => setUnreadOnly(true)}>
          unread
        </button>
      </div>
      <div className="scroll">
        {items.length === 0 && (
          <p className="empty">
            Nothing {unreadOnly ? "unread" : "yet"}. Threads you write in, are mentioned in, or have
            a task in show up here.
          </p>
        )}
        {items.map(({ thread, reasons, unread, news }) => {
          const last = threads.get(thread)?.at(-1);
          if (!last) return undefined;
          const why = reasons.map((reason) => (reason === "task" && news) || REASONS[reason]);
          return (
            <button
              key={thread}
              className={`row item-row ${unread > 0 || news ? "unread" : ""}`}
              aria-current={thread === selected}
              onClick={() => openThread(thread)}
            >
              <span className="avatar">{nameOf(last.author)[0]}</span>
              <span className="grow">
                <span className="who-said">
                  <strong>{nameOf(last.author)}</strong> <time>{age(last.posted_at, now)}</time>
                </span>
                <span className="title">{last.deleted ? "Message removed" : plain(last.text)}</span>
                <span className="about">
                  {why.join(", ")} in #{last.channel}
                </span>
              </span>
              {unread > 0 && <span className="count">{unread} new</span>}
            </button>
          );
        })}
      </div>
    </main>
  );
}
