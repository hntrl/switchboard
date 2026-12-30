import { type ShikiConfig } from "astro";

const keywords = `
  ADD AFTER AGGREGATE ALTER AND ANY AS ASC AT ATTACH ATTEMPTS AUTO BY CASE CAST CHECK COALESCE CREATE CRON CURRENT
  DAYS DEFAULT DELIVER DESC DESCRIPTION DETACH DROP ELSE END EVENT EVENTS EXISTS FIRST FROM GROUP HOURS
  IF IN INIT INNER INSERT INTO IS JOIN KEY KEYS LAST LEFT LIMIT LISTEN MAX MCP MINUTE MINUTES NOT NULLS OF OFF ON
  OPTIONS OR ORDER OUTER PARTITION POSITION PROJECTION PROJECTIONS REFRESH RESPONSE RESUME RETRY SECOND SECONDS SELECT
  SERVER SERVERS SESSION SHOW SKIP STATE STEP SUBSCRIPTION SUBSCRIPTIONS TARGET TARGETS THEN TO TOKEN TYPE TYPES
  UNIQUE UP UPCAST URL VALUES VERSION WHEN WHERE WINDOW WITH
`;
const types =
  "ARRAY BIGINT BOOLEAN DOUBLE PRECISION FALSE INT INTERVAL JSONB NULL TEXT TIMESTAMPTZ TRUE";
const words = (list: string) => `\\b(${list.trim().split(/\s+/).join("|")})\\b`;

/** Colors `sql` blocks as Switchboard's dialect, not as Postgres. The docs write keywords in capitals. */
export const dialect: NonNullable<ShikiConfig["langs"]>[number] = {
  name: "sql",
  scopeName: "source.switchboard",
  repository: {},
  patterns: [
    { match: "--.*$", name: "comment" },
    { begin: "'", end: "'", name: "string" },
    { match: words(keywords), name: "keyword" },
    { match: `${words(types)}|\\b\\d+(\\.\\d+)?\\b`, name: "constant" },
  ],
};
