import type { AddressInfo } from "node:net";
import { afterAll, beforeAll, expect, it } from "vitest";

import { createBrowserDesk, DESK_BOT_HEADER, DESK_SECRET_HEADER } from "./browser-desk.ts";

const secret = "s".repeat(40);
const desk = createBrowserDesk(secret);
let base = "";

beforeAll(async () => {
  await new Promise<void>((resolve) => { desk.server.listen(0, "127.0.0.1", resolve); });
  base = `http://127.0.0.1:${(desk.server.address() as AddressInfo).port}`;
});
afterAll(() => desk.close());

const post = (path: string, body: unknown, shown = secret) => fetch(base + path, { method: "POST", headers: { [DESK_SECRET_HEADER]: shown }, body: JSON.stringify(body) });

it("answers nothing without its secret, whichever bot a request names", async () => {
  const bot = encodeURIComponent(JSON.stringify({ id: "b", name: "B" }));
  for (const shown of ["", "s".repeat(39), "x".repeat(40)]) {
    expect((await post("/desk/call", {}, shown)).status).toBe(403);
    expect((await fetch(`${base}/api/bots/b/browser/live`, { headers: { [DESK_SECRET_HEADER]: shown, [DESK_BOT_HEADER]: bot } })).status).toBe(403);
  }
});

it("opens no browser for a turn that is over, though its call comes in late", async () => {
  const turn = { threadId: "t", generation: "g" };
  await post("/desk/release", turn);
  const answer = await post("/desk/call", { bot: { id: "b", name: "B" }, turn, roots: [], names: {}, params: { name: "agent_browser_open", arguments: { url: "about:blank" } } });
  expect(await answer.json()).toEqual({ isError: true, content: [{ type: "text", text: "This turn is over." }] });
  expect(desk.unused()).toBe(true);
});
