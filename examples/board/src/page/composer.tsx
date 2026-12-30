import { useState } from "react";

import { useStore } from "./store.ts";

/** Writes a reply in `thread`, or starts a thread in `channel`, or in one you name. */
export function Composer(props: {
  channel?: string;
  thread?: number;
  asTask?: boolean;
  suggested?: string;
}) {
  const { thread } = props;
  const { channels, call } = useStore();
  const [named, setChannel] = useState<string>();
  const channel = named ?? props.channel ?? props.suggested ?? "";
  const [text, setText] = useState("");
  const [labels, setLabels] = useState("");
  const [asTask, setAsTask] = useState(props.asTask ?? false);
  const [needs, setNeeds] = useState("");
  const [sending, setSending] = useState(false);

  const send = async () => {
    if (sending || !text.trim()) return;
    setSending(true);
    try {
      if (thread) await call("reply", thread, text);
      else {
        const pairs = labels.split(/\s+/).flatMap((pair) => {
          const at = pair.indexOf("=");
          return at > 0 ? [[pair.slice(0, at), pair.slice(at + 1)]] : [];
        });
        const id = await call("post", channel.replace(/^#/, ""), text, Object.fromEntries(pairs));
        const ids = needs.match(/\d+/g)?.map(Number) ?? [];
        if (asTask) await call("createTask", id, { needs: ids });
      }
      setText("");
      setLabels("");
      setNeeds("");
    } catch {
      // The page shows why, and the text stays.
    } finally {
      setSending(false);
    }
  };

  return (
    <form
      className="composer"
      onSubmit={(event) => {
        event.preventDefault();
        void send();
      }}
    >
      <datalist id="channels">
        {channels.map((known) => (
          <option key={known.channel} value={known.channel} />
        ))}
      </datalist>
      <textarea
        rows={props.asTask ? 1 : 2}
        value={text}
        placeholder={thread ? "reply to thread…" : asTask ? "create a task…" : "start a thread…"}
        aria-label={thread ? "Reply" : "Message"}
        onChange={({ target }) => setText(target.value)}
        onKeyDown={(event) => {
          if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
          event.preventDefault();
          void send();
        }}
      />
      <footer>
        {!thread && props.channel === undefined && (
          <input
            className="field"
            list="channels"
            placeholder="#channel"
            aria-label="Channel"
            value={channel}
            onChange={({ target }) => setChannel(target.value)}
          />
        )}
        {!thread && !props.asTask && (
          <>
            <input
              className="field"
              placeholder="label=value"
              aria-label="Labels"
              value={labels}
              onChange={({ target }) => setLabels(target.value)}
            />
            <label>
              <input
                type="checkbox"
                checked={asTask}
                onChange={({ target }) => setAsTask(target.checked)}
              />
              task
            </label>
          </>
        )}
        {asTask && (
          <input
            className="field"
            placeholder="needs #12"
            aria-label="Tasks it needs"
            value={needs}
            onChange={({ target }) => setNeeds(target.value)}
          />
        )}
        <span className="grow" />
        <span className="hint">enter to send</span>
        <button className="send" disabled={sending || !text.trim() || (!thread && !channel)}>
          send
        </button>
      </footer>
    </form>
  );
}
