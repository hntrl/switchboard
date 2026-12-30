import { glob } from "astro/loaders";
import { z } from "astro/zod";
import { defineCollection } from "astro:content";

import { idOf, PUBLISHED } from "./lib/links.ts";

export const collections = {
  docs: defineCollection({
    // The repo's own docs. The contributor pages beside them stay on GitHub.
    loader: glob({
      base: "../../docs",
      pattern: PUBLISHED,
      generateId: ({ entry }) => idOf(entry),
    }),
    // The spec has neither: its title is its heading.
    schema: z.strictObject({ title: z.string().optional(), description: z.string().optional() }),
  }),
};
