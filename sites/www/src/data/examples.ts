/**
 * The homepage's examples, in order: a card for each, which the reader clicks through. To add one, write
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
  label: string;
  /** One short line about it. */
  text: string;
  /** What the button that leads on from it says. */
  next: string;
  show: Part[];
}

/** What someone says, a block of the page that the agent writes, or a component of its own. */
export type Part =
  | { says: string }
  | { writes: string }
  | "servers"
  | "sent"
  | "answers"
  | "events";

const arr =
  "ARR is Stripe subscriptions times twelve, plus Salesforce contracts. Once a customer signs a contract, only count that.";
const review = "When Codex opens a pull request or pushes to one, have Claude review it.";

export const examples: Example[] = [
  {
    title: "Calculate ARR",
    page: "guide/shared-definitions",
    steps: [
      {
        label: "Attach",
        text: "Your customers are in two systems.",
        next: "Explain ARR",
        show: ["servers"],
      },
      {
        label: "Explain",
        text: "Tell your agent how to count them.",
        next: "Send",
        show: [{ says: arr }, "sent"],
      },
      {
        label: "Save",
        text: "Your agent saves the rule as a projection.",
        next: "Ask for it later",
        show: [{ says: arr }, { writes: "How ARR is calculated" }],
      },
      {
        label: "Ask",
        text: "Dune has signed a contract since. Any agent gets the same answers.",
        next: "Start again",
        show: ["answers"],
      },
    ],
  },
  {
    title: "Claude reviews Codex",
    page: "guide/review-pull-requests",
    steps: [
      {
        label: "Ask",
        text: "You only ask once.",
        next: "Send",
        show: [{ says: review }],
      },
      {
        label: "Subscribe",
        text: "Your agent picks out what Codex does on GitHub.",
        next: "See what happens",
        show: [{ says: review }, { writes: "Claude reviews Codex" }],
      },
      {
        label: "Watch",
        text: "Something happens on GitHub.",
        next: "Start again",
        show: ["events"],
      },
    ],
  },
];
