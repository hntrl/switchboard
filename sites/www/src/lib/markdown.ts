/** What the Markdown of docs/ needs to become a page. */
import { fileURLToPath } from "node:url";

import type { ShikiConfig } from "astro";
import { defineHastPlugin } from "satteri";

import { resolveLink } from "./links.ts";

type ShikiTransformer = NonNullable<ShikiConfig["transformers"]>[number];

/** Points links at pages, and drops the title, which the layout writes. */
export const docsPage = defineHastPlugin({
  name: "docs-page",
  element: [
    {
      filter: ["a"],
      visit(node, ctx) {
        const { href } = node.properties;
        if (typeof href !== "string" || !ctx.fileURL) return;
        ctx.setProperty(node, "href", resolveLink(href, fileURLToPath(ctx.fileURL)));
      },
    },
    { filter: ["h1"], visit: (node, ctx) => ctx.removeNode(node) },
  ],
});

/** The `title="…"` of a fence. */
export function fenceTitle(meta: string): string | undefined {
  return /\btitle="([^"]+)"/.exec(meta)?.[1];
}

/** Puts a code block in a figure, with its title as the caption. `.code` styles it, not `prose`. */
export const codeTitle: ShikiTransformer = {
  name: "code-title",
  root(root) {
    const title = fenceTitle(this.options.meta?.__raw ?? "");
    const block = root.children[0];
    if (block?.type !== "element") return;
    const caption = title && {
      type: "element" as const,
      tagName: "figcaption",
      properties: {},
      children: [{ type: "text" as const, value: title }],
    };
    root.children = [
      {
        type: "element",
        tagName: "figure",
        properties: { className: ["code", "not-prose", "my-6"] },
        children: caption ? [caption, block] : [block],
      },
    ];
  },
};
