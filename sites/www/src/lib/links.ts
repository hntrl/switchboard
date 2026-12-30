/** Where the files of docs/ end up on the site, and what the links between them become. */
import { existsSync, statSync } from "node:fs";
import { dirname, join, matchesGlob, relative, resolve } from "node:path";
import { cwd } from "node:process";

export const GITHUB = "https://github.com/hntrl/switchboard";

/** Where the site is served. Scripts in the browser get the path from `import.meta.env.BASE_URL`. */
export const SITE = "https://hntrl.github.io";
export const BASE = "/switchboard";

/** Astro runs in sites/www. */
const REPO = resolve(cwd(), "../..");
const DOCS = join(REPO, "docs");

/** The files of docs/ that are pages. */
export const PUBLISHED = ["spec.md", "{guide,reference,workers,cli}/**/*.md"];

/** The id of the page made from `file`, a path in docs/. */
export function idOf(file: string): string {
  return file === "spec.md" ? "reference/spec" : file.replace(/\.md$/, "");
}

/** The URL of `path`, which starts at the site's root. */
export function siteUrl(path: string): string {
  return BASE + path;
}

export function pageUrl(id: string): string {
  return siteUrl(`/docs/${id}/`);
}

export function markdownUrl(id: string): string {
  return siteUrl(`/docs/${id}/index.md`);
}

/**
 * What `link` in the document at `from` becomes: the page made from the file it points to, or that
 * file on GitHub when it isn't published. A link to a file that doesn't exist fails the build.
 */
export function resolveLink(link: string, from: string, url = pageUrl): string {
  if (/^([a-z]+:|#)/.test(link)) return link;
  const [path = "", hash] = link.split("#");
  const target = resolve(dirname(from), path);
  if (!existsSync(target)) throw new Error(`${relative(REPO, from)} links to ${link}, not a file`);
  const anchor = hash === undefined ? "" : `#${hash}`;
  const doc = relative(DOCS, target);
  if (PUBLISHED.some((pattern) => matchesGlob(doc, pattern))) return url(idOf(doc)) + anchor;
  const kind = statSync(target).isDirectory() ? "tree" : "blob";
  return `${GITHUB}/${kind}/main/${relative(REPO, target)}${anchor}`;
}
