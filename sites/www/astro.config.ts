import { satteri } from "@astrojs/markdown-satteri";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "astro/config";

import { dialect } from "./src/lib/dialect.ts";
import { BASE, SITE } from "./src/lib/links.ts";
import { codeTitle, docsPage } from "./src/lib/markdown.ts";

export default defineConfig({
  site: SITE,
  base: BASE,
  trailingSlash: "always",
  markdown: {
    // Text and quotes come out as they were written.
    processor: satteri({ hastPlugins: [docsPage], features: { smartPunctuation: false } }),
    shikiConfig: {
      theme: "github-light-high-contrast",
      langs: [dialect],
      langAlias: { ebnf: "text" },
      transformers: [codeTitle],
    },
  },
  vite: { plugins: [tailwindcss()] },
});
