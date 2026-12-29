/**
 * The homepage's usage examples, in order. To add one, write it up in docs/ and list it here: the SQL
 * is the block with that title on the page, so the docs' tests cover it.
 */
export interface Example {
  title: string;
  /** What's in backticks is set as code, here and in the steps. */
  text: string;
  /** The page of the docs it comes from. */
  page: string;
  steps: { text: string; sql: string }[];
}

export const examples: Example[] = [
  {
    title: "A check fails, Codex fixes it, Claude reviews the fix",
    text: "Each pull request keeps one Codex thread. When a second check fails there, it goes to the thread that fixed the first.",
    page: "guide/why-switchboard",
    steps: [
      {
        text: "Failed checks go to Codex, grouped by pull request.",
        sql: "Codex fixes failed checks",
      },
      {
        text: "Before its run ends, Codex records what it pushed.",
        sql: "Codex records the fix",
      },
      {
        text: "That record is what starts Claude. Codex never has to know there's a reviewer.",
        sql: "Claude reviews every fix",
      },
    ],
  },
  {
    title: "Answer a support thread once the customer stops typing",
    text: "People send three messages in a row. Switchboard waits for five quiet seconds, then hands Claude all three at once.",
    page: "guide/subscriptions",
    steps: [
      {
        text: "Each support thread is its own Claude session. The `WHERE` keeps Claude from answering itself.",
        sql: "Answer support threads",
      },
      {
        text: "Claude asks for a reply by recording a request. If it runs twice, the second request is refused.",
        sql: "One reply for each message",
      },
    ],
  },
  {
    title: "Send an agent to look at work that got stuck",
    text: "After five failed tries, Switchboard stops retrying and records why. Another agent can start from that record.",
    page: "guide/subscriptions",
    steps: [
      {
        text: "The supervisor hears about every stuck queue except its own.",
        sql: "An agent that looks after the others",
      },
    ],
  },
  {
    title: "See which agents are running, on a page that updates itself",
    text: "A middleware records when each deep agent starts and finishes. The page follows a query, so cards come and go without polling.",
    page: "guide/live-agent-cards",
    steps: [
      {
        text: "The two events become one row for each run.",
        sql: "A row for each run",
      },
      {
        text: "The page follows this one, and draws a card for each row.",
        sql: "Which ones, and since when?",
      },
    ],
  },
];
