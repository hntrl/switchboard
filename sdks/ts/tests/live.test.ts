import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { accessSync } from "node:fs";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { type IncomingMessage, type ServerResponse, createServer } from "node:http";
import { type AddressInfo, connect as dial, createServer as createProxy } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { env } from "node:process";
import { type TestContext, test } from "node:test";

import { type Row, StatementFailed, Switchboard } from "../src/index.js";
import { start, until } from "./testing.js";

const RUNNING = "SELECT count(*) AS n FROM runs WHERE last = 'run.started'";

const SETUP = `
  CREATE EVENT run.started VERSION 1 (id INT NOT NULL);
  CREATE EVENT run.finished VERSION 1 (id INT NOT NULL);
  CREATE PROJECTION runs AS
    SELECT id, latest_by_position(_event) AS last FROM run.* GROUP BY id;
  INSERT INTO run.started (id) VALUES (1);
  SELECT id FROM runs WITH (MIN_POSITION = 4)`;

const begin = (layer: Switchboard, id: number) =>
  layer.runStatement(`INSERT INTO run.started (id) VALUES (${id})`);

/** Collects what `layer.live` yields until the test ends. */
function follow(t: TestContext, layer: Switchboard, sql: string): Row[][] {
  const stop = new AbortController();
  const results: Row[][] = [];
  const following = (async () => {
    for await (const rows of layer.live(sql, { signal: stop.signal })) results.push(rows);
  })();
  t.after(async () => {
    stop.abort();
    await following;
  });
  return results;
}

test("a live read yields the rows now, and when they change", async (t) => {
  const layer = new Switchboard(await start(t, "live"));
  await layer.runStatement(SETUP);
  const results = follow(t, layer, RUNNING);
  await until(() => results.length === 1);
  await begin(layer, 2);
  await until(() => results.length === 2);
  await layer.runStatement(`
    INSERT INTO run.finished (id) VALUES (1), (2);
    SELECT id FROM runs WITH (MIN_POSITION = 7)`);
  await until(() => results.at(-1)?.[0]?.n === 0);
  assert.deepEqual(results.slice(0, 2), [[{ n: 1 }], [{ n: 2 }]]);
});

test("a live read ends when it's told to, and throws when it's refused", async (t) => {
  const layer = new Switchboard(await start(t, "live_ends"));
  await layer.runStatement(SETUP);
  for await (const rows of layer.live(RUNNING)) {
    assert.deepEqual(rows, [{ n: 1 }]);
    break;
  }
  const stop = new AbortController();
  const rows = layer.live(RUNNING, { signal: stop.signal });
  await rows.next();
  const waiting = rows.next();
  stop.abort();
  assert.deepEqual(await waiting, { done: true, value: undefined });
  const write = layer.live("INSERT INTO run.started (id) VALUES (2)");
  await assert.rejects(write.next(), StatementFailed);
  await assert.rejects(layer.live("SELECT nope FROM runs").next(), /nope/);
});

test("a live read that drops connects again, and yields the rows as they are then", async (t) => {
  const url = await start(t, "live_drops");
  const layer = new Switchboard(url);
  await layer.runStatement(SETUP);
  const { port } = new URL(url);
  let isUp = true;
  const cuts = new Set<() => void>();
  const proxy = createProxy((client) => {
    if (!isUp) return client.destroy();
    const server = dial(Number(port), "127.0.0.1");
    const cut = () => {
      client.destroy();
      server.destroy();
      cuts.delete(cut);
    };
    cuts.add(cut);
    for (const end of [client, server]) end.on("error", cut).on("close", cut);
    client.pipe(server).pipe(client);
    return undefined;
  });
  await once(proxy.listen(0, "127.0.0.1"), "listening");
  t.after(() => proxy.close());
  const { port: proxied } = proxy.address() as AddressInfo;
  const results = follow(t, new Switchboard(`http://127.0.0.1:${proxied}`), RUNNING);
  await until(() => results.length === 1);
  isUp = false;
  for (const cut of cuts) cut();
  await begin(layer, 2);
  await layer.select("SELECT id FROM runs WITH (MIN_POSITION = 5)");
  isUp = true;
  await until(() => results.length === 2);
  assert.deepEqual(results, [[{ n: 1 }], [{ n: 2 }]]);
});

/** A page that shows the count, and then tries what it isn't allowed. */
const page = (layer: string) => `<!doctype html>
<script type="importmap">{ "imports": { "zod": "/zod/index.js" } }</script>
<h1>…</h1>
<script type="module">
  import { Switchboard } from "/sdk/index.js";
  const tell = (path, text) => fetch(path, { method: "POST", body: text });
  const headers = { "content-type": "application/json" };
  const body = JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" });
  for (const path of ["/mcp", "/worker"]) {
    const call = fetch(new URL(path, "${layer}"), { method: "POST", headers, body });
    await tell("/tried", path + " " + (await call.then(() => "answered", () => "blocked")));
  }
  const live = fetch(new URL("/live?sql=${encodeURIComponent(RUNNING)}", "${layer}"));
  await tell("/tried", "/live " + (await live.then(() => "answered", () => "blocked")));
  for await (const [{ n }] of new Switchboard("${layer}").live(${JSON.stringify(RUNNING)})) {
    document.querySelector("h1").textContent = n + " running";
    await tell("/painted", document.querySelector("h1").textContent);
  }
</script>`;

const PACKAGE = new URL("../../", import.meta.url);

/** Serves the page and its modules, and opens it in a browser. */
async function open(t: TestContext, browser: string) {
  const tried: string[] = [];
  const painted: string[] = [];
  let layer = "";
  const answer = async (request: IncomingMessage, response: ServerResponse) => {
    const path = request.url ?? "/";
    if (request.method === "POST") {
      const text = (await request.toArray()).join("");
      (path === "/tried" ? tried : painted).push(text);
      response.end();
    } else if (path === "/") {
      response.setHeader("content-type", "text/html; charset=utf-8").end(page(layer));
    } else if (path.startsWith("/sdk/") || path.startsWith("/zod/")) {
      const file = path.replace("/sdk/", "dist/src/").replace("/zod/", "node_modules/zod/");
      const text = await readFile(new URL(file, PACKAGE));
      response.setHeader("content-type", "text/javascript").end(text);
    } else {
      response.writeHead(404).end();
    }
  };
  const site = createServer((request, response) => void answer(request, response));
  await once(site.listen(0, "127.0.0.1"), "listening");
  t.after(() => {
    site.closeAllConnections();
    site.close();
  });
  const origin = `http://127.0.0.1:${(site.address() as AddressInfo).port}`;
  const show = async (url: string) => {
    layer = url;
    const profile = await mkdtemp(join(tmpdir(), "switchboard-"));
    const flags = ["--headless", "--no-sandbox", "--disable-gpu", `--user-data-dir=${profile}`];
    const running = spawn(browser, [...flags, origin], { stdio: "ignore" });
    t.after(async () => {
      const exited = once(running, "exit");
      running.kill();
      await exited;
      await rm(profile, { recursive: true, force: true, maxRetries: 5 });
    });
  };
  return { origin, show, tried, painted };
}

/** CI has one. */
const browser = [env.CHROME, "/usr/bin/google-chrome", "/usr/bin/chromium"].find((path) => {
  try {
    accessSync(path ?? "");
    return true;
  } catch {
    return false;
  }
});
const skip = !browser && !env.CI && "there's no Chrome: set CHROME to its path";

test("a web page follows a count, and can't call anything else", { skip }, async (t) => {
  assert.ok(browser);
  const { origin, show, tried, painted } = await open(t, browser);
  const url = await start(t, "live_page", [origin]);
  const layer = new Switchboard(url);
  await layer.runStatement(SETUP);
  await show(url);
  await until(() => painted.length === 1);
  assert.deepEqual(tried, ["/mcp blocked", "/worker blocked", "/live answered"]);
  await begin(layer, 2);
  await until(() => painted.length === 2);
  assert.deepEqual(painted, ["1 running", "2 running"]);
});

test("a page from another origin gets nothing", { skip }, async (t) => {
  assert.ok(browser);
  const { show, tried, painted } = await open(t, browser);
  const url = await start(t, "live_other_page", ["http://localhost:5173"]);
  await new Switchboard(url).runStatement(SETUP);
  await show(url);
  await until(() => tried.length === 3);
  assert.deepEqual(tried, ["/mcp blocked", "/worker blocked", "/live blocked"]);
  assert.deepEqual(painted, []);
});
