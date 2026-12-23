import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { CHROME_BROWSER_SYSTEM_PROMPT } from "./browser/prompt.ts";
import { withScriptTool } from "./browser/script-tool.ts";
import { TOOL_LIST } from "./browser/tools.ts";
import { surfacePrompt } from "./surface.ts";
import { SIGN_IN_PROMPT } from "./system-prompt.ts";

const FILE = fileURLToPath(new URL("./rust/src/browser.json", import.meta.url));
const NO_SIGN_IN_TOOLS = " There is no fill_login or request_sign_in tool here. When a page needs a sign-in you cannot finish, a CAPTCHA, a passkey, payment details or another step only a person can do, ask the person in chat to do just that step in your browser, in the Browser tab of the Screen panel, and to tell you when it is done; then take a new snapshot and go on. Never ask for a password or a one-time code in chat.";

it("tells Pi of the browser's tools as the file server/rust tells them", () => {
  const { tools } = withScriptTool({ tools: TOOL_LIST }, true) as { tools: unknown };
  expect(CHROME_BROWSER_SYSTEM_PROMPT.endsWith(SIGN_IN_PROMPT)).toBe(true);
  const told = {
    tools,
    prompt: surfacePrompt({ computer: null, browser: true }) + CHROME_BROWSER_SYSTEM_PROMPT.slice(0, -SIGN_IN_PROMPT.length) + NO_SIGN_IN_TOOLS,
  };
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(FILE, `${JSON.stringify(told, null, 1)}\n`);
  expect(told, "What a bot is told of its browser changed. Rewrite the file server/rust reads with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/browser-vectors.test.ts.").toEqual(JSON.parse(readFileSync(FILE, "utf8")));
});
