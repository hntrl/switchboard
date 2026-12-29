/** The docs' sections and pages, in order. A page that isn't here fails the build. */
export interface Section {
  title: string;
  pages: { id: string; label: string }[];
}

export const sections: Section[] = [
  {
    title: "Guide",
    pages: [
      { id: "guide/getting-started", label: "Getting started" },
      { id: "guide/why-switchboard", label: "Why Switchboard" },
      { id: "guide/events", label: "Events" },
      { id: "guide/mcp-servers", label: "MCP servers" },
      { id: "guide/subscriptions", label: "Subscriptions" },
      { id: "guide/agent-runs", label: "Agent runs" },
      { id: "guide/projections", label: "Projections" },
      { id: "guide/running-the-server", label: "Running the server" },
    ],
  },
  {
    title: "Workers",
    pages: [
      { id: "workers/overview", label: "Overview" },
      { id: "workers/codex", label: "Codex" },
      { id: "workers/claude", label: "Claude" },
      { id: "workers/pi", label: "Pi" },
      { id: "workers/langgraph", label: "LangGraph" },
      { id: "workers/custom", label: "Write a worker" },
      { id: "workers/typescript-sdk", label: "TypeScript SDK" },
      { id: "workers/python-sdk", label: "Python SDK" },
    ],
  },
  {
    title: "Reference",
    pages: [
      { id: "reference/run-statement", label: "switchboard_run_statement" },
      { id: "reference/spec", label: "Spec" },
    ],
  },
];
