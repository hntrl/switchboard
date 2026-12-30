/**
 * The docs' sections, in the header's order, and the pages in each one's sidebar. A page that isn't
 * here fails the build. `swb docs` reads this file too, for the pages' order.
 */
export interface Section {
  title: string;
  groups: [Group, ...Group[]];
}

export interface Group {
  /** The heading over its pages, if they need one. */
  title?: string;
  pages: [PageLink, ...PageLink[]];
}

export interface PageLink {
  id: string;
  /** What the sidebar calls it, under its group's heading. */
  label: string;
}

export const sections: Section[] = [
  {
    title: "Guide",
    groups: [
      {
        pages: [
          { id: "guide/getting-started", label: "Getting started" },
          { id: "guide/why-switchboard", label: "Why Switchboard" },
          { id: "guide/events", label: "Events" },
          { id: "guide/mcp-servers", label: "MCP servers" },
          { id: "guide/subscriptions", label: "Subscriptions" },
          { id: "guide/agent-runs", label: "Agent runs" },
          { id: "guide/projections", label: "Projections" },
          { id: "guide/shared-definitions", label: "Shared definitions" },
          { id: "guide/review-pull-requests", label: "Review pull requests" },
          { id: "guide/daily-report", label: "Daily reports" },
          { id: "guide/live-agent-cards", label: "Live agent cards" },
          { id: "guide/board", label: "Message board" },
          { id: "guide/task-handler", label: "A task handler" },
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
        ],
      },
      {
        title: "Write your own worker",
        pages: [
          { id: "workers/custom", label: "Write a worker" },
          { id: "workers/typescript-sdk", label: "TypeScript SDK" },
          { id: "workers/python-sdk", label: "Python SDK" },
        ],
      },
    ],
  },
  {
    title: "Reference",
    groups: [
      {
        title: "MCP Server",
        pages: [
          { id: "reference/run-statement", label: "run_statement" },
          { id: "reference/mcp-events", label: "MCP Events" },
        ],
      },
      {
        title: "SQL",
        pages: [
          { id: "reference/sql/overview", label: "Overview" },
          { id: "reference/sql/events", label: "Events" },
          { id: "reference/sql/insert", label: "INSERT" },
          { id: "reference/sql/select", label: "SELECT" },
          { id: "reference/sql/mcp-servers", label: "MCP servers" },
          { id: "reference/sql/subscriptions", label: "Subscriptions" },
          { id: "reference/sql/targets", label: "Targets" },
          { id: "reference/sql/projections", label: "Projections" },
          { id: "reference/system-objects", label: "System objects" },
        ],
      },
      {
        title: "Protocol and spec",
        pages: [
          { id: "reference/worker-protocol", label: "Worker protocol" },
          { id: "reference/spec", label: "Spec" },
        ],
      },
    ],
  },
  {
    title: "CLI",
    groups: [
      {
        pages: [
          { id: "cli/overview", label: "swb" },
          { id: "cli/docs", label: "swb docs" },
        ],
      },
    ],
  },
];
