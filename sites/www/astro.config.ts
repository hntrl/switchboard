import { satteri } from "@astrojs/markdown-satteri";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig, fontProviders } from "astro/config";

import { dialect } from "./src/lib/dialect.ts";
import { BASE, SITE } from "./src/lib/links.ts";
import { codeTitle, docsPage } from "./src/lib/markdown.ts";
import { theme } from "./src/lib/theme.ts";

/** A variable font from its Fontsource package. Astro sizes the fallback to match, so text doesn't move. */
function font(name: string, cssVariable: `--${string}`, fallback: string) {
  const file = name.toLowerCase().replaceAll(" ", "-");
  const src = `@fontsource-variable/${file}/files/${file}-latin-wght-normal.woff2`;
  return {
    provider: fontProviders.local(),
    name,
    cssVariable,
    fallbacks: [fallback],
    options: { variants: [{ src: [src] }] as [{ src: [string] }] },
  };
}

export default defineConfig({
  site: SITE,
  base: BASE,
  trailingSlash: "always",
  fonts: [
    font("Big Shoulders Display", "--face-display", "sans-serif"),
    font("Atkinson Hyperlegible Next", "--face-text", "sans-serif"),
    font("Commit Mono", "--face-mono", "monospace"),
  ],
  markdown: {
    // Text and quotes come out as they were written.
    processor: satteri({ hastPlugins: [docsPage], features: { smartPunctuation: false } }),
    shikiConfig: {
      theme,
      langs: [dialect],
      langAlias: { ebnf: "text" },
      transformers: [codeTitle],
    },
  },
  vite: { plugins: [tailwindcss()] },
});
