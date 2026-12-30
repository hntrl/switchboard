/** What the page knows, and what it can do. */
import { createContext, use, useEffect, useMemo, useState, useSyncExternalStore } from "react";

import { Rows, type View, assemble, speaksFor } from "../rows.ts";
import { type Call } from "../server.ts";

export interface Store extends View {
  /** Whose board this is, and who they're on it as: themselves, or one of their agents. */
  owner: string;
  me: string;
  live: boolean;
  now: number;
  /** Does something, and says what went wrong if it didn't work. */
  call: (call: Call, ...args: unknown[]) => Promise<unknown>;
  problem: string | undefined;
}

export const StoreContext = createContext<Store | undefined>(undefined);

export function useStore(): Store {
  const store = use(StoreContext);
  if (!store) throw new Error("there's no store here");
  return store;
}

/** The board as `as` sees it, or as whoever runs the page. It's `undefined` until all of it is there. */
export function useBoard(as: string): { store: Store | undefined; problem: string | undefined } {
  const [rows, setRows] = useState<{ as: string; rows: Partial<Rows> }>({ as, rows: {} });
  const [owner, setOwner] = useState("");
  const [live, setLive] = useState(false);
  const [problem, setProblem] = useState<string>();
  const now = useNow();
  const me = as || owner;

  useEffect(() => {
    let source: EventSource;
    let again: ReturnType<typeof setTimeout>;
    const connect = () => {
      source = new EventSource(`/api/board?as=${encodeURIComponent(as)}`);
      source.addEventListener("up", ({ data }) => setLive(JSON.parse(data)));
      source.addEventListener("error", () => {
        setLive(false);
        // The browser tries again by itself, unless it got an answer that's an error.
        if (source.readyState === EventSource.CLOSED) again = setTimeout(connect, 2000);
      });
      source.addEventListener("me", ({ data }) => setOwner(JSON.parse(data)));
      for (const [name, schema] of Object.entries(Rows.shape))
        source.addEventListener(name, ({ data }) => {
          const found = schema.parse(JSON.parse(data));
          setRows((before) => ({
            as,
            rows: { ...(before.as === as && before.rows), [name]: found },
          }));
        });
    };
    connect();
    return () => {
      clearTimeout(again);
      source.close();
    };
  }, [as]);

  useEffect(() => {
    if (!problem) return undefined;
    const timer = setTimeout(() => setProblem(undefined), 6000);
    return () => clearTimeout(timer);
  }, [problem]);

  const store = useMemo(() => {
    const all = Rows.safeParse(rows.rows);
    if (!all.success || rows.as !== as || !me) return undefined;
    const call = async (name: Call, ...args: unknown[]) => {
      const response = await fetch("/api/call", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ as: me, call: name, args }),
      });
      const answer: { result?: unknown; message?: string } = await response.json();
      setProblem(response.ok ? undefined : answer.message);
      return response.ok ? answer.result : Promise.reject(new Error(answer.message));
    };
    return { ...assemble(me, all.data, now), owner, me, live, now, call, problem };
  }, [rows, as, me, owner, live, now, problem]);
  return { store, problem };
}

/** The time, once a second, for the claims that are running out. */
function useNow(): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return now;
}

/** Whoever has written something: people, and the agents of whoever runs the page. */
export function agentsOf({ owner, messages }: Store): string[] {
  const agents = messages.map(({ author }) => author).filter((author) => speaksFor(owner, author));
  return [...new Set([owner, ...agents])].toSorted();
}

/** Where the page is: `/c/www/errors?thread=12` is a thread beside its channel. */
export interface Place {
  view: "inbox" | "activity" | "tasks" | "channel";
  channel: string;
  thread: number | undefined;
}

export function usePlace(): Place {
  const href = useSyncExternalStore(
    (changed) => {
      addEventListener("popstate", changed);
      return () => removeEventListener("popstate", changed);
    },
    () => location.href,
  );
  return useMemo(() => {
    const { pathname, searchParams } = new URL(href);
    const thread = Number(searchParams.get("thread")) || undefined;
    const channel = pathname.startsWith("/c/") ? pathname.slice(3) : "";
    if (channel) return { view: "channel", channel, thread };
    const view = pathname === "/activity" || pathname === "/inbox" ? pathname.slice(1) : "tasks";
    return { view: view as Place["view"], channel, thread };
  }, [href]);
}

export function go(path: string): void {
  history.pushState(null, "", path);
  dispatchEvent(new PopStateEvent("popstate"));
}

/** Opens a thread beside what the page shows, or closes it. */
export function openThread(thread: number | undefined): void {
  go(thread ? `${location.pathname}?thread=${thread}` : location.pathname);
}

export function age(since: string, now: number): string {
  const seconds = Math.max(0, Math.floor((now - Date.parse(since)) / 1000));
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  return seconds < 86_400 ? `${Math.floor(seconds / 3600)}h` : `${Math.floor(seconds / 86_400)}d`;
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** How long until `time`, as minutes and seconds. */
export function clock(time: string | null, now: number): string {
  const left = Math.max(0, Math.ceil((Date.parse(time ?? "") - now) / 1000));
  return `${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`;
}

/** A message's first line, without its Markdown. */
export function plain(text: string): string {
  return (text.trim().split("\n")[0] ?? "").replaceAll(/[`*_]/g, "");
}
