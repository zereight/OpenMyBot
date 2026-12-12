import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { afterEach, describe, expect, it } from "vitest";

import type { SendTurnInput, ThreadId } from "../contracts.ts";
import { OWN_APPS_SERVER } from "../../shared/own-apps.ts";
import { removeTempDir } from "../testing/cleanup.ts";
import { noteToolUse, useToolUsageFile } from "../tool-usage.ts";
import { piToolMenu } from "./pi-mcp-servers.ts";

const dirs: string[] = [];
afterEach(async () => { for (const dir of dirs.splice(0)) await removeTempDir(dir); });

describe("the Pi tool menu", () => {
  it("lists the computer up front for a place the turn names or a bot that used it lately, and searches it otherwise", () => {
    const dir = mkdtempSync(join(tmpdir(), "omb-pi-menu-"));
    dirs.push(dir);
    useToolUsageFile(join(dir, "usage.json"));
    noteToolUse("screen-bot", "computer", "click");
    const turn = (botId: string, threadId: string, extra: Partial<SendTurnInput> = {}): SendTurnInput => ({ threadId: threadId as ThreadId, botId, text: "hi", ...extra });

    const chat = piToolMenu(turn("chat-bot", "t1"), 400_000);
    expect(chat.core).toEqual({ agents: 0, browser: 2, composio: 2, [OWN_APPS_SERVER]: 2 });
    expect(piToolMenu(turn("chat-bot", "t2", { preloadComputerTools: true }), 400_000).core).toMatchObject({ agents: 0, computer: 1 });
    expect(piToolMenu(turn("screen-bot", "t3"), 400_000).core).toMatchObject({ agents: 0, computer: 1 });
  });
});
