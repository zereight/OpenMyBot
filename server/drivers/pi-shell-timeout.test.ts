import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import extension from "./pi-mcp-extension.ts";

type Handler = Parameters<Parameters<typeof extension>[0]["on"]>[1];

const handlers = new Map<string, Handler>();
let dir: string;

beforeEach(async () => {
  dir = mkdtempSync(join(tmpdir(), "omb-pi-timeout-"));
  const config = join(dir, "config.json");
  writeFileSync(config, "{}");
  vi.stubEnv("OMB_MCP_CONFIG", config);
  handlers.clear();
  await extension({ registerTool() {}, on: (event, handler) => { handlers.set(event, handler); } });
});

afterEach(() => {
  vi.unstubAllEnvs();
  rmSync(dir, { recursive: true, force: true });
});

const call = (toolName: string, timeout: unknown, toolCallId = "call-1") => {
  const input = { command: "echo hi", timeout };
  return { input, verdict: handlers.get("tool_call")!({ toolName, toolCallId, input }) };
};
const result = (toolCallId = "call-1") => handlers.get("tool_result")!({
  toolCallId, content: [{ type: "text", text: "hi" }], structuredContent: { output: "hi" },
});

describe("Pi shell timeouts", () => {
  it.each([["bash", 901], ["bash", 90_000], ["powershell", 1500]])("runs %s with 900 seconds when asked for %d and says so once", (tool, timeout) => {
    const { input, verdict } = call(tool, timeout);
    expect(verdict).toBeUndefined();
    expect(input.timeout).toBe(900);
    expect(result()).toEqual({
      content: [{ type: "text", text: "hi" }, { type: "text", text: expect.stringMatching(new RegExp(`${timeout} .*900.*seconds`)) }],
      structuredContent: { output: "hi" },
    });
    expect(result()).toBeUndefined();
  });

  it.each([[undefined, 120], [0.5, 0.5], [900, 900]])("keeps timeout %s as %d without a notice", (timeout, expected) => {
    const { input, verdict } = call("bash", timeout);
    expect(verdict).toBeUndefined();
    expect(input.timeout).toBe(expected);
    expect(result()).toBeUndefined();
  });

  it.each([0, -1, NaN, Infinity, null, "90"])("refuses timeout %s", (timeout) => {
    expect(call("bash", timeout).verdict).toMatchObject({ block: true, reason: expect.stringMatching(/seconds/) });
  });

  it("names the capped call only", () => {
    call("bash", 2000, "long");
    call("bash", 60, "short");
    expect(result("short")).toBeUndefined();
    expect(result("long")).toBeDefined();
  });
});
