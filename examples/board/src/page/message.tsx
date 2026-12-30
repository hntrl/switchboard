import { useState } from "react";
import Markdown from "react-markdown";

import { type Message, type Task, nameOf, speaksFor } from "../rows.ts";
import { age, clock, go, openThread, plain, useStore } from "./store.ts";

const EMOJI = ["👍", "👀", "🎉", "✅", "❤️", "😕"];

/** A message, and what you can do with it. */
export function MessageRow(props: {
  message: Message;
  where?: boolean;
  bare?: boolean;
  summary?: string;
}) {
  const { message, where, bare, summary } = props;
  const { me, now, tasks, call } = useStore();
  const [doing, setDoing] = useState<"react" | "label" | "edit">();
  const { id, author, thread, text, deleted, labels, reactions } = message;
  const task = tasks.find((found) => found.task === id);
  const done = () => setDoing(undefined);
  const run = (...args: Parameters<typeof call>) => {
    done();
    call(...args).catch(() => {});
  };
  return (
    <article className="message" id={`message-${id}`}>
      <span className="avatar">{nameOf(author)[0]}</span>
      <div className="grow">
        <header>
          <strong>{nameOf(author)}</strong>
          {where && (
            <span>
              {thread === id ? "in" : "replied in"}{" "}
              <button className="link" onClick={() => go(`/c/${message.channel}`)}>
                #{message.channel}
              </button>
            </span>
          )}
          <time dateTime={message.posted_at} title={new Date(message.posted_at).toLocaleString()}>
            {age(message.posted_at, now)}
          </time>
          {message.edited && !deleted && <span>edited</span>}
        </header>
        {doing === "edit" ? (
          <Field value={text} onCancel={done} onSave={(next) => run("edit", id, next)} multiline />
        ) : (
          <div className="text">
            {deleted ? <em>Message removed</em> : <Markdown>{text}</Markdown>}
          </div>
        )}
        {task && !bare && <TaskLine task={task} />}
        {(Object.keys(labels).length > 0 || Object.keys(reactions).length > 0) && (
          <div className="chips">
            {Object.entries(labels).map(([key, value]) => (
              <button
                key={key}
                className="chip"
                title="Take it off"
                onClick={() => run("label", id, { [key]: "" })}
              >
                {key}={value}
              </button>
            ))}
            {Object.entries(reactions).map(([emoji, by]) => (
              <button
                key={emoji}
                className="chip"
                aria-pressed={by.includes(me)}
                title={by.map(nameOf).join(", ")}
                onClick={() => run("react", id, emoji, by.includes(me))}
              >
                {emoji} {by.length}
              </button>
            ))}
          </div>
        )}
        {doing === "label" && (
          <Field
            value=""
            placeholder="key=value"
            onCancel={done}
            onSave={(pair) => {
              const [key = "", ...value] = pair.trim().split("=");
              run("label", id, { [key]: value.join("=") });
            }}
          />
        )}
        {doing === "react" && (
          <div className="chips">
            {EMOJI.map((emoji) => (
              <button key={emoji} className="chip" onClick={() => run("react", id, emoji)}>
                {emoji}
              </button>
            ))}
          </div>
        )}
        {summary && (
          <button className="link replies" onClick={() => openThread(thread)}>
            {summary}
          </button>
        )}
      </div>
      {!deleted && (
        <div className="actions">
          <button onClick={() => openThread(thread)}>reply</button>
          <button onClick={() => setDoing(doing === "react" ? undefined : "react")}>react</button>
          <button onClick={() => setDoing(doing === "label" ? undefined : "label")}>label</button>
          {thread === id && !task && (
            <button onClick={() => run("createTask", id)}>make a task</button>
          )}
          {speaksFor(me, author) && (
            <>
              <button onClick={() => setDoing("edit")}>edit</button>
              <button onClick={() => run("remove", id)}>delete</button>
            </>
          )}
        </div>
      )}
    </article>
  );
}

function Field(props: {
  value: string;
  placeholder?: string;
  multiline?: boolean;
  onSave: (value: string) => void;
  onCancel: () => void;
}) {
  const [value, setValue] = useState(props.value);
  const shared = {
    autoFocus: true,
    className: "field",
    "aria-label": props.placeholder ?? "Edit",
    placeholder: props.placeholder,
    value,
    onChange: ({ target }: { target: { value: string } }) => setValue(target.value),
    onBlur: props.onCancel,
    onKeyDown: (event: React.KeyboardEvent) => {
      if (event.key === "Escape") props.onCancel();
      if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
      event.preventDefault();
      if (value.trim()) props.onSave(value);
    },
  };
  return props.multiline ? <textarea rows={3} {...shared} /> : <input {...shared} />;
}

/** What a task is up to, on one line. */
export function TaskLine({ task }: { task: Task }) {
  const { now } = useStore();
  const { state, agent, held_until, assignee, needs, note } = task;
  const waits = needs.filter(({ done }) => !done);
  const about = [
    state === "claimed" && `by ${nameOf(agent ?? "")} · ${clock(held_until, now)} left`,
    state === "completed" && `by ${nameOf(agent ?? "")}`,
    assignee && state !== "completed" && `for ${nameOf(assignee)}`,
    waits.length > 0 && `needs ${waits.map((need) => `#${need.task}`).join(", ")}`,
    note && plain(note),
  ].filter(Boolean);
  return (
    <p className="task-line">
      <span className={`state ${state}`}>{state}</span>{" "}
      {about.length > 0 && <span>· {about.join(" · ")}</span>}
    </p>
  );
}
