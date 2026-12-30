import { type ReactNode, useLayoutEffect, useRef, useState } from "react";

import { type Message, type Reason, type State, nameOf } from "../rows.ts";
import { Composer } from "./composer.tsx";
import { MessageRow } from "./message.tsx";
import { age, clock, openThread, plural, useStore } from "./store.ts";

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

const TABS: (State | "open" | "all")[] = [
  "open",
  "waiting",
  "ready",
  "claimed",
  "blocked",
  "completed",
  "failed",
  "canceled",
  "all",
];
const OVER = new Set<State>(["completed", "failed", "canceled"]);

export function Tasks({ selected }: { selected: number | undefined }) {
  const { tasks, now } = useStore();
  const [tab, setTab] = useState<(typeof TABS)[number]>("open");
  const shown = tasks.filter(({ state }) =>
    tab === "open" ? !OVER.has(state) : tab === "all" || state === tab,
  );
  return (
    <main>
      <Header title="tasks" about="oldest first" />
      <div className="tabs">
        {TABS.map((name) => (
          <button key={name} aria-pressed={name === tab} onClick={() => setTab(name)}>
            {name}
          </button>
        ))}
      </div>
      <div className="scroll">
        {shown.length === 0 && <p className="empty">No tasks here.</p>}
        {shown.map((task) => {
          const { state, agent, needs, note, held_until } = task;
          const waits = needs.filter(({ done }) => !done).map((need) => `#${need.task}`);
          return (
            <button
              key={task.task}
              className="row task"
              aria-current={task.task === selected}
              onClick={() => openThread(task.task)}
            >
              <span className={`state ${state}`}>{state}</span>
              <span className="id">#{task.task}</span>
              <span className="grow title">{plain(task.title)}</span>
              <span className="about">
                {state === "claimed" && `${nameOf(agent ?? "")} · ${clock(held_until, now)}`}
                {state === "waiting" && `needs ${waits.join(", ")}`}
                {state !== "claimed" && state !== "waiting" && note}
              </span>
              <span className="about">#{task.channel}</span>
            </button>
          );
        })}
      </div>
      <Composer asTask />
    </main>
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

/** A message's first line, without its Markdown. */
function plain(text: string): string {
  return (text.trim().split("\n")[0] ?? "").replaceAll(/[`*_]/g, "");
}
