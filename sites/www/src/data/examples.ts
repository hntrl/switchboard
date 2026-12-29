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
    title: "One agent fixes, another reviews",
    text: "A check fails on a pull request, and that starts the fixer. The fixer doesn't know there's a reviewer. It pushes a fix and says so.",
    page: "guide/why-switchboard",
    steps: [
      {
        text: "The fixer says what it did.",
        sql: "Codex records the fix",
      },
      {
        text: "You've asked for a review of every fix, so the reviewer starts.",
        sql: "Review every fix",
      },
    ],
  },
];
