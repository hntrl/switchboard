/** Drives the page in Chrome, over its DevTools protocol. */

import { spawn } from "node:child_process";
import { once } from "node:events";
import { accessSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { env } from "node:process";
import { createInterface } from "node:readline";

/** @import { TestContext } from "node:test" */

/** CI has one. */
const chrome = [env["CHROME"], "/usr/bin/google-chrome", "/usr/bin/chromium"].find((path) => {
  try {
    accessSync(path ?? "");
    return true;
  } catch {
    return false;
  }
});
export const skip = !chrome && !env["CI"] && "there's no Chrome: set CHROME to its path";

/**
 * Opens `url` in a browser until the test ends.
 * @param {TestContext} t
 * @param {string} url
 */
export async function open(t, url) {
  const profile = await mkdtemp(join(tmpdir(), "switchboard-"));
  const flags = ["--headless", "--no-sandbox", "--disable-gpu", "--window-size=1360,850"];
  const own = ["--remote-debugging-port=0", `--user-data-dir=${profile}`];
  const browser = spawn(chrome ?? "", [...flags, ...own, "about:blank"], {
    stdio: ["ignore", "ignore", "pipe"],
  });
  t.after(async () => {
    const exited = once(browser, "exit");
    browser.kill();
    await exited;
    await rm(profile, { recursive: true, force: true, maxRetries: 5 });
  });
  let port = "";
  for await (const line of createInterface(browser.stderr)) {
    port = /^DevTools listening on ws:\/\/[^:]+:(\d+)/.exec(line)?.[1] ?? "";
    if (port) break;
  }
  const tabs = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
  const tab = tabs.find((/** @type {{ type: string }} */ { type }) => type === "page");
  const socket = new WebSocket(tab.webSocketDebuggerUrl);
  await once(socket, "open");
  let calls = 0;
  /** @param {string} method @param {object} [params] @returns {Promise<any>} */
  const call = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++calls;
      const answered = (/** @type {MessageEvent} */ { data }) => {
        const answer = JSON.parse(data);
        if (answer.id !== id) return;
        socket.removeEventListener("message", answered);
        if (answer.error) reject(new Error(answer.error.message));
        else resolve(answer.result);
      };
      socket.addEventListener("message", answered);
      socket.send(JSON.stringify({ id, method, params }));
    });

  await call("Page.navigate", { url });
  return {
    /** What `code` gives in the page. @param {string} code @returns {Promise<any>} */
    async run(code) {
      const params = { expression: code, awaitPromise: true, returnByValue: true };
      const { result, exceptionDetails } = await call("Runtime.evaluate", params);
      if (exceptionDetails) throw new Error(exceptionDetails.exception?.description);
      return result.value;
    },
    /** @param {string} file */
    async picture(file) {
      const { data } = await call("Page.captureScreenshot", { format: "png" });
      await writeFile(file, data, "base64");
    },
  };
}
