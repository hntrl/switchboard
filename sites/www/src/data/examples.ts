/**
 * The homepage's examples, in order: a card for each, which the reader steps through. To add one, write
 * it up in docs/ and list it here. Code and results are the blocks with those titles on the page, so the
 * docs' tests cover them.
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
  show: Part[];
}

/**
 * What someone says, code that `by` runs, a result, or something of its own: the servers and customers of
 * the ARR example, the first few GitHub events of the review, or the merges and the report of the last one.
 */
export type Part =
  | { by: string; says: string }
  | { by: string; code: string }
  | { result: string }
  | { events: number }
  | { delivered: boolean }
  | "servers"
  | "customers"
  | "report";

const arr = {
  by: "You",
  says: "ARR is Stripe subscriptions times twelve, plus Salesforce contracts. Once a customer signs a contract, only count that.",
};
const review = {
  by: "You",
  says: "When Codex opens a pull request or pushes to one, have Claude review it.",
};
const report = { by: "You", says: "Write me a report each day of what merged." };

export const examples: Example[] = [
  {
    title: "Calculate ARR",
    page: "guide/shared-definitions",
    steps: [
      {
        text: "Your customers are in two systems, so attach both.",
        show: ["servers"],
      },
      { text: "Tell your agent how to count them.", show: [arr, "customers"] },
      {
        text: "Your agent saves the rule as a projection.",
        show: [arr, { by: "Your agent writes", code: "How ARR is calculated" }],
      },
      {
        text: "Weeks later, any agent can look it up. Dune has signed a contract since.",
        show: [
          { by: "You", says: "What's our ARR?" },
          { by: "Any agent runs", code: "What's our ARR?" },
          { result: "ARR" },
        ],
      },
      {
        text: "Every question gets the same rule. Dune counts once, for its contract.",
        show: [
          { by: "Your co-worker", says: "Who is it from?" },
          { by: "Their agent runs", code: "Who is it from?" },
          { result: "ARR by customer" },
        ],
      },
    ],
  },
  {
    title: "Claude reviews Codex",
    page: "guide/review-pull-requests",
    steps: [
      { text: "You only ask once.", show: [review] },
      {
        text: "Your agent sends what Codex does on GitHub to Claude.",
        show: [review, { by: "Your agent writes", code: "Claude reviews Codex" }],
      },
      {
        text: "Ada opens a pull request. She isn't Codex, so nothing starts.",
        show: [{ events: 1 }],
      },
      { text: "Codex opens one too. That goes to Claude, which starts.", show: [{ events: 2 }] },
      {
        text: "Claude's own review isn't from Codex, so it doesn't start another.",
        show: [{ events: 3 }],
      },
    ],
  },
  {
    title: "Get a daily report",
    page: "guide/daily-report",
    steps: [
      { text: "You only ask once.", show: [report] },
      {
        text: "Your agent collects what merges, with a batch for each day.",
        show: [report, { by: "Your agent writes", code: "A report for each day" }],
      },
      { text: "Monday's merges come in, and wait.", show: [{ delivered: false }] },
      {
        text: "A day after the last one, Monday's are delivered together.",
        show: [{ delivered: true }],
      },
      { text: "You get Monday's report.", show: ["report"] },
    ],
  },
];
