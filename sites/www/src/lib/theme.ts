import type { ShikiConfig } from "astro";

const color = (foreground: string, ...scope: string[]) => ({ scope, settings: { foreground } });

/** The colors of code, chosen to be readable on `--color-wash` in global.css. */
export const theme: NonNullable<ShikiConfig["theme"]> = {
  name: "switchboard",
  type: "light",
  fg: "#0f1830",
  bg: "#f6f8fc",
  settings: [
    color("#4a5672", "comment"),
    color("#0c47c9", "keyword", "storage", "support.type.property-name"),
    color("#a83c00", "string"),
    color("#7a2e9e", "constant"),
    color("#0f1830", "keyword.operator"),
  ],
};
