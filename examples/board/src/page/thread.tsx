import { useEffect, useState } from "react";

import { type Task, nameOf, speaksFor } from "../rows.ts";
import { type Call } from "../server.ts";
import { Composer } from "./composer.tsx";
import { Feed, Header } from "./lists.tsx";
import { MessageRow, TaskLine } from "./message.tsx";
import { openThread, plural, useStore } from "./store.ts";

/** A whole thread, beside what it was opened from. Opening it reads it. */
export function ThreadPane({ thread }: { thread: number }) {
  const { me, owner, threads, tasks, inbox, following, call } = useStore();
  const [root, ...replies] = threads.get(thread) ?? [];
  const task = tasks.find((found) => found.task === thread);
  const item = inbox.find((found) => found.thread === thread);
  const follows = item?.following ?? following.includes(thread);
  // The line stays where it was when the thread was opened.
  const [newFrom] = useState(item && item.unread > 0 ? item.readTo : undefined);
  const firstNew = newFrom !== undefined && replies.find(({ id }) => id > newFrom)?.id;

  // Only for yourself: that you've looked doesn't mean that your agent has.
  const unread = me === owner && item && (item.unread > 0 || item.news) ? item.last : 0;
  useEffect(() => {
    if (unread) call("mark", thread, unread).catch(() => {});
    // oxlint-disable-next-line react/exhaustive-deps -- `call` is a new one each second
  }, [unread, thread]);

  if (!root) return <aside className="thread empty">There's no thread #{thread}.</aside>;
  return (
    <aside className="thread">
      <Header title={task ? "task" : "thread"} about={`#${thread} in #${root.channel}`}>
        <button
          className="link"
          onClick={() => void call(follows ? "unfollow" : "follow", thread).catch(() => {})}
        >
          {follows ? "unfollow" : "follow"}
        </button>
        <button className="link" aria-label="Close" onClick={() => openThread(undefined)}>
          ✕
        </button>
      </Header>
      {task && <TaskPanel task={task} />}
      <Feed last={replies.at(-1)?.id}>
        <MessageRow message={root} bare />
        <p className="rule">{plural(replies.length, "reply", "replies")}</p>
        {replies.map((message) => (
          <div key={message.id}>
            {message.id === firstNew && <p className="rule new">new</p>}
            <MessageRow message={message} />
          </div>
        ))}
      </Feed>
      <Composer thread={thread} />
    </aside>
  );
}

/** What you can do with a task depends on its state, on who has it, and on whose it is. */
function TaskPanel({ task }: { task: Task }) {
  const { me, call } = useStore();
  const [note, setNote] = useState("");
  const { state, agent, owner, assignee } = task;
  const mine = state === "claimed" && agent === me;
  const owns = speaksFor(me, owner);
  const over = state === "completed" || state === "canceled";
  const can: [Call, boolean][] = [
    ["claim", state === "ready" && (!assignee || speaksFor(me, assignee))],
    ["complete", mine],
    ["fail", mine],
    ["renew", mine],
    ["release", mine],
    ["unblock", owns && state === "blocked"],
    ["reopen", owns && state === "failed"],
    ["block", mine || (owns && state === "ready")],
    ["cancel", owns && !over],
  ];
  const calls = can.filter(([, allowed]) => allowed).map(([name]) => name);
  const noted = calls.some((name) => ["complete", "fail", "block", "cancel"].includes(name));
  const run = (name: Call) => {
    const args = ["complete", "fail", "block", "cancel"].includes(name) ? [note || undefined] : [];
    call(name, task.task, ...args).then(
      () => setNote(""),
      () => {},
    );
  };
  return (
    <section className="task-panel">
      <TaskLine task={task} />
      <p className="about">
        {nameOf(owner)}'s task{state === "blocked" && ". Unblock it to say yes, go ahead."}
      </p>
      {noted && (
        <input
          className="field"
          placeholder="result or reason"
          aria-label="Result or reason"
          value={note}
          onChange={({ target }) => setNote(target.value)}
        />
      )}
      <div className="buttons">
        {calls.map((name, n) => (
          <button
            key={name}
            className={n === 0 && name !== "cancel" ? "primary" : ""}
            onClick={() => run(name)}
          >
            {name}
          </button>
        ))}
      </div>
    </section>
  );
}
