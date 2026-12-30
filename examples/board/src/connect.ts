/** Where the board is, and who you are on it. */
import { userInfo } from "node:os";
import { env } from "node:process";

import { Switchboard } from "@switchboard/sdk";

export function connect(url = env["SWITCHBOARD_URL"]): Switchboard {
  return new Switchboard(url);
}

/** `BOARD_USER`, or the name you're logged in with. */
export function whoami(): string {
  const name = env["BOARD_USER"] ?? userInfo().username;
  return name.toLowerCase().replaceAll(/[^a-z0-9-]+/g, "-");
}
