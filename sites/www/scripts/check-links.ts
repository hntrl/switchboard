/** Checks every link inside the built site: it has the base, and its file and `#anchor` exist. */
import { existsSync, globSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { exit } from "node:process";

import { BASE } from "../src/lib/links.ts";

const DIST = resolve("dist");

const problems = new Set<string>();
let checked = 0;
for (const page of globSync("**/*.{html,md,css}", { cwd: DIST })) {
  const text = readFileSync(join(DIST, page), "utf8");
  // A Markdown link in a page's text isn't a link, and a fence can hold anything.
  const links = page.endsWith(".md")
    ? text.replace(/^```[\s\S]*?^```$/gm, "").matchAll(/\]\(([^)\s]+)\)/g)
    : page.endsWith(".css")
      ? text.matchAll(/url\(["']?([^"')]+)/g)
      : text.matchAll(/ (?:href|src)="([^"]+)"/g);
  for (const [, link = ""] of links) {
    if (/^[a-z]+:/.test(link)) continue;
    const [url = "", anchor] = link.split("#");
    if (url !== "" && !url.startsWith(`${BASE}/`)) {
      problems.add(`${page}: ${link} doesn't start with ${BASE}/`);
      continue;
    }
    const path = url.slice(BASE.length);
    const file = path === "" ? page : path.endsWith("/") ? `${path}index.html` : path;
    checked += 1;
    if (!existsSync(join(DIST, file))) problems.add(`${page}: ${link} doesn't exist`);
    else if (anchor && !hasAnchor(file, anchor))
      problems.add(`${page}: ${link} has no such heading`);
  }
}
if (checked === 0) problems.add("no links found: is dist/ built?");
if (problems.size > 0) {
  console.error([...problems].join("\n"));
  exit(1);
}
console.log(`links: ok (${checked})`);

/** The headings of a Markdown copy are those of the page beside it. */
function hasAnchor(file: string, anchor: string): boolean {
  const page = readFileSync(join(DIST, file.replace(/\.md$/, ".html")), "utf8");
  return page.includes(` id="${anchor}"`);
}
