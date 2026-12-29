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
    ],
  },
  {
    title: "Workers",
    pages: [{ id: "workers/overview", label: "Overview" }],
  },
  {
    title: "Reference",
    pages: [
      { id: "reference/run-statement", label: "switchboard_run_statement" },
      { id: "reference/spec", label: "Spec" },
    ],
  },
];
