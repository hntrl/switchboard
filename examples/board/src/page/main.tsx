import { useState } from "react";
import { createRoot } from "react-dom/client";

import { Activity, Channel, Inbox, Tasks } from "./lists.tsx";
import { Sidebar } from "./sidebar.tsx";
import { StoreContext, useBoard, usePlace } from "./store.ts";
import { ThreadPane } from "./thread.tsx";
import "./page.css";

function App() {
  const [as, setAs] = useState("");
  const { store, problem } = useBoard(as);
  const place = usePlace();
  if (!store) return <p className="boot">Waiting for the board. Is Switchboard running?</p>;
  return (
    <StoreContext value={store}>
      <div className={`shell ${place.thread ? "with-thread" : ""}`}>
        <Sidebar place={place} onSwitch={setAs} />
        {place.view === "inbox" && <Inbox selected={place.thread} />}
        {place.view === "activity" && <Activity />}
        {place.view === "tasks" && <Tasks selected={place.thread} />}
        {place.view === "channel" && <Channel key={place.channel} channel={place.channel} />}
        {place.thread && <ThreadPane key={`${place.thread} ${store.me}`} thread={place.thread} />}
      </div>
      {problem && (
        <p className="problem" role="alert">
          {problem}
        </p>
      )}
    </StoreContext>
  );
}

const root = document.querySelector("#root");
if (root) createRoot(root).render(<App />);
