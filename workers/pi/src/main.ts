#!/usr/bin/env node
import { hostname } from "node:os";
import process from "node:process";
import { parseArgs } from "node:util";

import { Switchboard, serve } from "@switchboard/sdk";

import { TARGET_TYPE, Worker } from "./index.js";

const HELP = `usage: switchboard-pi [options]

Serves targets of type \`pi\`: a session per key, and a prompt per delivery.

  --url URL          the Switchboard server (SWITCHBOARD_URL, or http://127.0.0.1:7922)
  --target NAME      serve only this target. Repeatable; every \`pi\` target by default
  --concurrency N    prompts at once per subscription (1, as a target's runs share a directory)
`;

const { values } = parseArgs({
  options: {
    url: { type: "string", default: process.env.SWITCHBOARD_URL ?? "http://127.0.0.1:7922" },
    target: { type: "string", multiple: true },
    concurrency: { type: "string", default: "1" },
    help: { type: "boolean", short: "h" },
  },
});
const concurrency = Number(values.concurrency);
if (values.help || !Number.isInteger(concurrency) || concurrency < 1) {
  console.log(HELP);
  process.exit(values.help ? 0 : 2);
}

const layer = new Switchboard(values.url, {
  worker: `${hostname()}-${process.pid}-${crypto.randomUUID().slice(0, 8)}`,
});
await layer.runStatement(TARGET_TYPE);
const stop = new AbortController();
for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, () => stop.abort());
await serve(layer, new Worker(layer).deliver, {
  type: "pi",
  concurrency,
  signal: stop.signal,
  ...(values.target ? { targets: values.target } : {}),
});
