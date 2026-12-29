/**
 * The homepage's examples, in order. Each one is a story told in steps, with one picture that changes
 * from step to step. To add one, write it up in docs/ and list it here. Code and results are the blocks
 * with those titles on the page, so the docs' tests cover them.
 */
export interface Example {
  /** What to pick it by. */
  title: string;
  text: string;
  /** The page of the docs it comes from. */
  page: string;
  /** The agents in the picture, from left to right. It has room for two. */
  agents: string[];
  steps: Step[];
}

export interface Step {
  text: string;
  /** What a person says to their agent. */
  ask?: string;
  code?: { by: string; block: string };
  /** A block with a `SELECT`'s result, shown as a table. */
  result?: string;
  /** What the agent tells the person. */
  answer?: string;
  picture: Picture;
}

/** What's new in the picture. The rest stays as the step before left it, besides `asking`. */
export interface Picture {
  /** The person talks to their agent. */
  asking?: true;
  /** The events that Switchboard records: what happened, and a detail. */
  events?: [string, string][];
  /** How many of the events your agent reads, when it isn't all of them. */
  reads?: number;
  /** A number that Switchboard keeps, below what it's called. */
  total?: [string, string];
  /** Agents by name. An agent is in the picture from the first step that names it. */
  agents?: Record<string, { note: string; working?: boolean }>;
}

export const examples: Example[] = [
  {
    title: "Fix a failed check",
    text: "You say what you want once. After that, a failed check gets fixed and the fix gets reviewed, and nobody has to pass it along.",
    page: "guide/why-switchboard",
    agents: ["fixer", "reviewer"],
    steps: [
      {
        text: "You ask your agent in plain words, and it writes the SQL.",
        ask: "When a check fails on a pull request, have someone fix it.",
        code: { by: "Your agent writes", block: "Fix every failed check" },
        picture: { asking: true, agents: { fixer: { note: "waits for a failed check" } } },
      },
      {
        text: "Then you add a second pair of eyes.",
        ask: "Then have someone else review the fix.",
        code: { by: "Your agent writes", block: "Review every fix" },
        picture: { asking: true, agents: { reviewer: { note: "waits for a fix" } } },
      },
      {
        text: "A check fails. Your CI tells Switchboard, and the fixer starts.",
        code: { by: "Your CI writes", block: "A check fails" },
        picture: {
          events: [["Check failed", "unit tests"]],
          agents: { fixer: { note: "fixes the tests", working: true } },
        },
      },
      {
        text: "The fixer pushes, and says what it did.",
        code: { by: "The fixer writes", block: "Codex records the fix" },
        picture: {
          events: [["Fix pushed", "Pinned the fixture that raced."]],
          agents: { fixer: { note: "pushed a fix", working: true } },
        },
      },
      {
        text: "That starts the reviewer, who already knows what was fixed.",
        code: { by: "The reviewer gets", block: "What the reviewer gets" },
        picture: {
          agents: {
            fixer: { note: "done" },
            reviewer: { note: "reviews the fix", working: true },
          },
        },
      },
      {
        text: "Later, you wonder what happened. Your agent looks it up.",
        ask: "What happened with pull request 101?",
        code: { by: "Your agent writes", block: "What happened to pull request 101?" },
        result: "What happened",
        answer: "The unit tests failed. The fixer pinned a fixture that raced, and pushed the fix.",
        picture: { asking: true, agents: { reviewer: { note: "done" } } },
      },
    ],
  },
  {
    title: "Calculate ARR",
    text: "Ask three agents for your annual recurring revenue and you can get three numbers. Say once how it's calculated, and they all give the same one.",
    page: "guide/shared-definitions",
    agents: ["board writer"],
    steps: [
      {
        text: "You say how ARR is calculated, and your agent writes it down.",
        ask: "ARR is the monthly price of every active subscription, times twelve. Leave out trials.",
        code: { by: "Your agent writes", block: "How ARR is calculated" },
        picture: {
          asking: true,
          total: ["ARR", "price × 12"],
          agents: { "board writer": { note: "writes the board update" } },
        },
      },
      {
        text: "Customers sign up and upgrade. Cedar is on a trial, so it doesn't count.",
        code: { by: "Your billing system writes", block: "Customers sign up" },
        picture: {
          events: [
            ["Acorn joins", "$100 a month"],
            ["Birch joins", "$300 a month"],
            ["Cedar joins", "on a trial"],
            ["Acorn upgrades", "$200 a month"],
          ],
          total: ["ARR", "$6,000"],
        },
      },
      {
        text: "Another agent writes the board update. It reads the same rule, so it gets the same number.",
        code: { by: "The board writer writes", block: "What's our ARR?" },
        result: "ARR",
        picture: { agents: { "board writer": { note: "puts in $6,000", working: true } } },
      },
      {
        text: "Birch leaves, and the number moves.",
        code: { by: "Your billing system writes", block: "A customer leaves" },
        picture: {
          events: [["Birch leaves", ""]],
          total: ["ARR", "$2,400"],
          agents: { "board writer": { note: "done" } },
        },
      },
      {
        text: "You wonder what it was before that. Your agent looks back.",
        ask: "What was ARR before Birch left?",
        code: { by: "Your agent writes", block: "Before Birch left" },
        result: "ARR before Birch left",
        answer: "$6,000 a year: $2,400 from Acorn and $3,600 from Birch.",
        picture: { asking: true, reads: 4, total: ["ARR before Birch left", "$6,000"] },
      },
    ],
  },
];
