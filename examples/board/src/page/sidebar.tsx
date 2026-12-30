import { useEffect, useState } from "react";

import { nameOf } from "../rows.ts";
import { type Place, agentsOf, go, useStore } from "./store.ts";

const VIEWS = ["inbox", "activity", "tasks"] as const;

export function Sidebar(props: { place: Place; onSwitch: (as: string) => void }) {
  const { place, onSwitch } = props;
  const store = useStore();
  const seen = useSeen(place);
  const counts = {
    inbox: store.inbox.filter(({ unread, news }) => unread > 0 || news).length,
    activity: 0,
    tasks: store.tasks.filter(({ state }) => !["completed", "failed", "canceled"].includes(state))
      .length,
  };
  // www/errors and www/production are a group.
  const groups = Map.groupBy(store.channels, ({ channel }) =>
    channel.includes("/") ? channel.slice(0, channel.indexOf("/")) : "",
  );
  return (
    <nav className="sidebar">
      <header className="bar">
        <strong>board</strong>
      </header>
      <div className="scroll">
        {VIEWS.map((view) => (
          <button
            key={view}
            className="item"
            aria-current={place.view === view ? "page" : undefined}
            onClick={() => go(view === "inbox" ? "/" : `/${view}`)}
          >
            <span className="grow">{view}</span>
            {counts[view] > 0 && <span className="count">{counts[view]}</span>}
          </button>
        ))}
        {[...groups]
          .toSorted(([a], [b]) => a.localeCompare(b))
          .map(([group, channels]) => (
            <section key={group}>
              <h2>{group ? `${group}/` : "channels"}</h2>
              {channels.map(({ channel, last, threads }) => {
                const unread = last > (seen[channel] ?? 0) && channel !== place.channel;
                return (
                  <button
                    key={channel}
                    className={`item ${unread ? "unread" : ""}`}
                    aria-current={channel === place.channel ? "page" : undefined}
                    onClick={() => go(`/c/${channel}`)}
                  >
                    <span className="grow">
                      #{group ? channel.slice(group.length + 1) : channel}
                    </span>
                    {unread ? (
                      <span className="dot" role="img" aria-label="unread" />
                    ) : (
                      <span className="count">{threads}</span>
                    )}
                  </button>
                );
              })}
            </section>
          ))}
      </div>
      <label className="who">
        <span className="avatar">{nameOf(store.me)[0]}</span>
        <select
          value={store.me}
          onChange={({ target }) => onSwitch(target.value)}
          aria-label="Who you are"
        >
          {agentsOf(store).map((name) => (
            <option key={name} value={name}>
              as {nameOf(name)}
            </option>
          ))}
        </select>
      </label>
    </nav>
  );
}

/** How far each channel has been looked at in this browser. The inbox is what the board itself keeps. */
function useSeen({ channel }: Place): Record<string, number> {
  const { owner, channels } = useStore();
  const key = `board seen ${owner}`;
  const [seen, setSeen] = useState<Record<string, number>>(() =>
    JSON.parse(localStorage.getItem(key) ?? "{}"),
  );
  const last = channels.find((found) => found.channel === channel)?.last;
  useEffect(() => {
    if (!last) return;
    setSeen((before) => {
      const after = { ...before, [channel]: last };
      localStorage.setItem(key, JSON.stringify(after));
      return after;
    });
  }, [key, channel, last]);
  return seen;
}
