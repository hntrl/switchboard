/**
 * The homepage's examples, in order: a card for each, which the reader steps through. To add one, write
 * it up in docs/ and list it here. A step shows one thing, and what an example says is what its page says.
 */
export interface Example {
  title: string;
  /** The page of the docs it comes from. */
  page: string;
  steps: Step[];
}

export interface Step {
  /** One short line about it. */
  text: string;
  show: Show;
}

export type Show =
  /** What someone asks for. */
  | { says: string }
  /** The block with this title on the example's page, so the docs' tests cover it. */
  | { code: string }
  /** A few things, and then what an agent is doing about them. */
  | { list: string[]; working?: string }
  | { question: string; answer: string }
  | { title: string; body: string };

export const examples: Example[] = [
  {
    title: "Calculate ARR",
    page: "guide/shared-definitions",
    steps: [
      { text: "Attach Stripe and Salesforce.", show: { list: ["Stripe", "Salesforce"] } },
      {
        text: "Tell your agent how to count.",
        show: {
          says: "ARR is Stripe subscriptions times twelve, plus Salesforce contracts. Once a customer signs a contract, only count that.",
        },
      },
      { text: "It saves the rule as a projection.", show: { code: "How ARR is calculated" } },
      {
        text: "Now any agent can answer.",
        show: { question: "What's our ARR?", answer: "$50,400" },
      },
    ],
  },
  {
    title: "Claude reviews Codex",
    page: "guide/review-pull-requests",
    steps: [
      {
        text: "Ask once.",
        show: { says: "When Codex opens a pull request or pushes to one, have Claude review it." },
      },
      { text: "Your agent writes a subscription.", show: { code: "Claude reviews Codex" } },
      {
        text: "From then on, Claude starts by itself.",
        show: { list: ["Codex opened #102"], working: "Claude is reviewing #102" },
      },
    ],
  },
  {
    title: "Get a daily report",
    page: "guide/daily-report",
    steps: [
      { text: "Ask once.", show: { says: "Write me a report each day of what merged." } },
      { text: "Your agent writes a subscription.", show: { code: "A report for each day" } },
      {
        text: "Monday's merges are collected.",
        show: { list: ["Faster exports", "Dark mode", "Fix Safari sign-in"] },
      },
      {
        text: "A day after the last one, you get the report.",
        show: {
          title: "Monday, December 28",
          body: "Three pull requests merged. Exports are faster and the app has a dark mode. Signing in works in Safari again.",
        },
      },
    ],
  },
  {
    title: "See which agents are running",
    page: "guide/live-agent-cards",
    steps: [
      {
        text: "Each agent records when it starts and finishes.",
        show: {
          list: ["release-notes started", "changelog-reader started", "copy-editor started"],
        },
      },
      { text: "A web page follows a query.", show: { code: "Which ones, and since when?" } },
      {
        text: "It shows the ones running, and updates itself.",
        show: { list: ["release-notes", "changelog-reader", "copy-editor"] },
      },
    ],
  },
];
