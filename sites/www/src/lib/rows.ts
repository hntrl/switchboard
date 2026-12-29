/** Reads the rows of the `INSERT`s in a block of the docs, with the event each is for. */
export function parseInserts(sql: string): { event: string; values: string[] }[] {
  return sql.split(";").flatMap((statement) => {
    const [head = "", rows = ""] = statement.split("VALUES");
    const event = head.match(/INTO ([\w.]+)/)?.[1];
    if (!event) return [];
    return [...rows.matchAll(/\(([^)]*)\)/g)].map(([, row]) => ({
      event,
      values: row!.split(",").map((value) => value.trim().replaceAll("'", "")),
    }));
  });
}

export const dollars = (amount: number | string) => `$${Number(amount).toLocaleString("en-US")}`;
