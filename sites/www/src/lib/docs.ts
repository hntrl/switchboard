import { type CollectionEntry, getCollection } from "astro:content";
import { resolve } from "node:path";

import { markdownUrl, resolveLink } from "./links.ts";
import { fenceTitle } from "./markdown.ts";
import { type Section, sections } from "./navigation.ts";

export interface Page {
  id: string;
  section: Section;
  title: string;
  description: string | undefined;
  entry: CollectionEntry<"docs">;
}

/** Every page, in the order of the header and its sidebars. */
export async function getPages(): Promise<Page[]> {
  const entries = new Map((await getCollection("docs")).map((entry) => [entry.id, entry]));
  const pages = sections.flatMap((section) =>
    section.groups
      .flatMap(({ pages }) => pages)
      .map(({ id }) => {
        const entry = entries.get(id);
        if (!entry) throw new Error(`navigation.ts lists ${id}, which isn't in docs/`);
        entries.delete(id);
        const title = entry.data.title ?? /^# (.+)$/m.exec(entry.body ?? "")?.[1];
        if (!title) throw new Error(`docs/${id}.md has no title`);
        const { description } = entry.data;
        return { id, section, title, description, entry };
      }),
  );
  if (entries.size > 0) throw new Error(`not in navigation.ts: ${[...entries.keys()].join(", ")}`);
  return pages;
}

/** The page as Markdown, with links that work from anywhere. */
export function toMarkdown({ title, description, entry }: Page): string {
  const { body = "", filePath = "" } = entry;
  const from = resolve(filePath);
  let fenced = false;
  const lines = body.split("\n").map((line) => {
    if (line.startsWith("```")) fenced = !fenced;
    if (fenced) return line;
    return line.replace(
      /\]\(([^)\s]+)\)/g,
      (_, link) => `](${resolveLink(link, from, markdownUrl)})`,
    );
  });
  const text = lines.join("\n").trim();
  if (!entry.data.title) return `${text}\n`;
  return `# ${title}\n\n${description ? `${description}\n\n` : ""}${text}\n`;
}

/** The code block titled `title` on a page, so that what the homepage shows is tested there. */
export async function getSnippet(id: string, title: string): Promise<string> {
  const page = (await getPages()).find((page) => page.id === id);
  const fences = page?.entry.body?.matchAll(/^```(.*)\n([\s\S]*?)\n```$/gm) ?? [];
  for (const [, info = "", code] of fences) {
    if (code && fenceTitle(info) === title) return code;
  }
  throw new Error(`${id} has no code block titled "${title}"`);
}
