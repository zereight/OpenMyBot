import { spawn, type ChildProcess } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { createPhoneHold } from "./phone-screen/hold.ts";
import { MCP_GATE } from "./proxy-paths.ts";
import { createPhoneGate } from "./routes/phone-gate.ts";
import { TurnResources } from "./turn-resources.ts";

const SCREEN = '0: "Search" bounds=0,100,200,180 class=android.widget.TextView';
const EARLIER_AND_LATER = "Steps before it were done; do not repeat them. Later steps were not performed.";
const HANDED_BACK_TEXT = "The person has handed the phone back. This call was NOT performed: the screen may have changed. Call read_screen, then continue the task.";

describe.skipIf(process.platform === "win32")("phone MCP calls through a stand-in adb", () => {
  type Response = { result: { content: Array<{ type: string; text: string }>; isError?: boolean } };
  type Call = (name: string, args: Record<string, unknown>, cancel?: "this call" | "another call") => Promise<Response>;
  let home = "";
  let adb = "";
  const proxies: ChildProcess[] = [];
  let call: Call;
  const adbLog = () => (existsSync(join(home, "adb.log")) ? readFileSync(join(home, "adb.log"), "utf8").trim().split("\n") : []);
  const DUMP = "-s FAKE123 shell uiautomator dump /dev/tty";

  const startProxy = (harness: Record<string, string> = {}): Call => {
    const env: NodeJS.ProcessEnv = { ...process.env, OMB_ADB_PATH: adb };
    delete env.OMB_HARNESS_URL;
    delete env.OMB_PHONE_TOKEN;
    delete env.PH_ANDROID_SERIAL;
    const proxy = spawn(MCP_GATE, ["phone"], { env: { ...env, ...harness }, stdio: ["pipe", "pipe", "ignore"] });
    proxies.push(proxy);
    const waiting = new Map<number, (response: Response) => void>();
    createInterface({ input: proxy.stdout! }).on("line", (line) => {
      const response = JSON.parse(line) as Response & { id: number };
      waiting.get(response.id)?.(response);
    });
    let id = 0;
    return (name, args, cancel) => new Promise((resolve) => {
      waiting.set(++id, resolve);
      proxy.stdin!.write(`${JSON.stringify({ jsonrpc: "2.0", id, method: "tools/call", params: { name, arguments: args } })}\n`);
      const cancelled = JSON.stringify({ jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: cancel === "this call" ? id : id + 1000 } });
      if (cancel) setTimeout(() => proxy.stdin!.write(`${cancelled}\n`), 100);
    });
  };

  beforeAll(() => {
    home = mkdtempSync(join(tmpdir(), "omb-phone-mcp-"));
    adb = join(home, "adb");
    writeFileSync(adb, `#!/bin/sh
echo "$*" >> "$(dirname "$0")/adb.log"
case "$*" in
  "devices -l") printf 'List of devices attached\\nFAKE123 device usb:1-2 product:husky model:Pixel_8 transport_id:4\\n' ;;
  *"uiautomator dump /dev/tty") printf '%s' '<?xml version="1.0" encoding="UTF-8"?><hierarchy rotation="0"><node text="Search" resource-id="" class="android.widget.TextView" content-desc="" bounds="[0,100][200,180]" /></hierarchy>' ;;
  *"cmd package query-activities"*) echo "com.ubercab/.presidio.RootActivity" ;;
  *"wm size") echo "Physical size: 1080x2400" ;;
esac
`);
    chmodSync(adb, 0o755);
    call = startProxy();
  });
  afterAll(() => {
    for (const proxy of proxies) proxy.kill();
    rmSync(home, { recursive: true, force: true });
  });

  it.each([
    { name: "read_screen", args: {}, text: SCREEN, adb: [DUMP] },
    { name: "open_app", args: { name: "Uber" }, text: "Opened Uber (com.ubercab)", adb: ["-s FAKE123 shell cmd package query-activities --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER", "-s FAKE123 shell monkey -p com.ubercab -c android.intent.category.LAUNCHER 1"] },
    { name: "tap_text", args: { text: "search" }, text: 'Tapped "Search"', adb: [DUMP, "-s FAKE123 shell input tap 100 140"] },
    { name: "tap", args: { x: 540, y: 1200 }, text: "Tapped 540,1200", adb: ["-s FAKE123 shell input tap 540 1200"] },
    { name: "swipe", args: { direction: "up" }, text: "Swiped up", adb: ["-s FAKE123 shell wm size", "-s FAKE123 shell input swipe 540 1800 540 600 260"] },
    { name: "type_text", args: { text: "iPad mini" }, text: "Typed text into the focused Android field", adb: ["-s FAKE123 shell input text iPad%smini"] },
    { name: "press", args: { key: "enter" }, text: "Pressed enter", adb: ["-s FAKE123 shell input keyevent KEYCODE_ENTER"] },
  ])("$name returns its single-call text", async ({ name, args, text, adb }) => {
    rmSync(join(home, "adb.log"), { force: true });
    expect((await call(name, args)).result).toEqual({ content: [{ type: "text", text }] });
    expect(adbLog()).toEqual(["devices -l", ...adb]);
  });

  it("runs a batch's steps in one call and returns the screen only at its read_screen step", async () => {
    rmSync(join(home, "adb.log"), { force: true });
    const response = await call("batch", { steps: [{ action: "tap_text", text: "Search" }, { action: "wait", seconds: 0 }, { action: "read_screen" }] });
    expect(response.result).toEqual({ content: [{ type: "text", text: `1. tap_text: Tapped "Search"\n2. wait: Waited 0 s\n3. read_screen:\n${SCREEN}` }] });
    expect(adbLog()).toEqual(["devices -l", DUMP, "-s FAKE123 shell input tap 100 140", DUMP]);
  });

  it("passes a step's coerced index and exact on to tap_text", async () => {
    const twoMatches = join(home, "adb-two-matches");
    writeFileSync(twoMatches, `#!/bin/sh
echo "$*" >> "$(dirname "$0")/adb.log"
case "$*" in
  "devices -l") printf 'List of devices attached\\nFAKE123 device usb:1-2 product:husky model:Pixel_8 transport_id:4\\n' ;;
  *"uiautomator dump /dev/tty") printf '%s' '<?xml version="1.0" encoding="UTF-8"?><hierarchy rotation="0"><node text="Search" resource-id="" class="android.widget.TextView" content-desc="" bounds="[0,100][200,180]" /><node text="Search history" resource-id="" class="android.widget.TextView" content-desc="" bounds="[0,300][200,380]" /></hierarchy>' ;;
esac
`);
    chmodSync(twoMatches, 0o755);
    const onTwoMatches = startProxy({ OMB_ADB_PATH: twoMatches });
    rmSync(join(home, "adb.log"), { force: true });
    const response = await onTwoMatches("batch", { steps: [{ action: "tap_text", text: "search", index: "1" }, { action: "tap_text", text: "history", exact: "true" }] });
    expect(response.result).toEqual({ content: [{ type: "text", text: `1. tap_text: Tapped "Search history"\nStep 2 failed: No visible Android text matches "history". Its effect is unknown; call read_screen or screenshot before trying it again. ${EARLIER_AND_LATER}` }] });
    expect(adbLog()).toEqual(["devices -l", DUMP, "-s FAKE123 shell input tap 100 340", DUMP]);
  });

  it("refuses an invalid batch before touching the phone", async () => {
    rmSync(join(home, "adb.log"), { force: true });
    const response = await call("batch", { steps: [{ action: "read_screen" }, { action: "tap" }] });
    expect(response.result).toEqual({ content: [{ type: "text", text: 'Step 2 (tap) needs x and y, e.g. {"action":"tap","x":540,"y":1200}. No step was performed.' }], isError: true });
    expect(adbLog()).toEqual([]);
  });

  it("keeps a single tool to its own action whatever action its arguments name", async () => {
    rmSync(join(home, "adb.log"), { force: true });
    expect((await call("tap", { x: 540, y: 1200, action: "press", key: "home" })).result).toEqual({ content: [{ type: "text", text: "Tapped 540,1200" }] });
    expect(adbLog()).toEqual(["devices -l", "-s FAKE123 shell input tap 540 1200"]);
  });

  it("runs a batch on the device its serial names", async () => {
    rmSync(join(home, "adb.log"), { force: true });
    const response = await call("batch", { serial: "MISSING", steps: [{ action: "tap", x: 540, y: 1200 }] });
    expect(response.result).toEqual({ content: [{ type: "text", text: "The selected Android phone is not connected or allowed" }], isError: true });
    expect(adbLog()).toEqual(["devices -l"]);
  });

  it.each([
    { cancel: "this call" as const, rest: `Stopped before step 2: The client cancelled this call. ${EARLIER_AND_LATER}`, adb: [] },
    { cancel: "another call" as const, rest: "2. tap: Tapped 540,1200", adb: ["-s FAKE123 shell input tap 540 1200"] },
  ])("stops a batch at the next step only when the client cancels $cancel", async ({ cancel, rest, adb }) => {
    rmSync(join(home, "adb.log"), { force: true });
    const response = await call("batch", { steps: [{ action: "wait", seconds: 0.4 }, { action: "tap", x: 540, y: 1200 }] }, cancel);
    expect(response.result).toEqual({ content: [{ type: "text", text: `1. wait: Waited 0.4 s\n${rest}` }] });
    expect(adbLog()).toEqual(["devices -l", ...adb]);
  });

  it.each([
    { name: "batch", args: { steps: [{ action: "tap", x: 540, y: 1200 }] }, result: { content: [{ type: "text", text: "The client cancelled this call." }], isError: true }, adb: [] },
    { name: "tap", args: { x: 540, y: 1200 }, result: { content: [{ type: "text", text: "Tapped 540,1200" }] }, adb: ["devices -l", "-s FAKE123 shell input tap 540 1200"] },
  ])("a cancel notice during the phone claim stops a batch from starting, not a single tool: $name", async ({ name, args, result, adb }) => {
    const harness = createServer((request, response) => {
      request.resume();
      setTimeout(() => response.writeHead(200).end("{}"), 300);
    });
    await new Promise<void>((resolve) => harness.listen(0, "127.0.0.1", resolve));
    try {
      const { port } = harness.address() as AddressInfo;
      const claimed = startProxy({ OMB_HARNESS_URL: `http://127.0.0.1:${port}`, OMB_PHONE_TOKEN: "tok" });
      rmSync(join(home, "adb.log"), { force: true });
      const response = await claimed(name, args, "this call");
      expect(response.result).toEqual(result);
      expect(adbLog()).toEqual(adb);
    } finally {
      harness.close();
    }
  });

  it("stops a batch at the next step once the harness refuses the claim", async () => {
    const answers = [200, 200, 409];
    const harness = createServer((request, response) => {
      request.resume();
      response.writeHead(answers.shift() ?? 409).end("{}");
    });
    await new Promise<void>((resolve) => harness.listen(0, "127.0.0.1", resolve));
    try {
      const { port } = harness.address() as AddressInfo;
      const claimed = startProxy({ OMB_HARNESS_URL: `http://127.0.0.1:${port}`, OMB_PHONE_TOKEN: "tok" });
      rmSync(join(home, "adb.log"), { force: true });
      const response = await claimed("batch", { steps: [{ action: "tap", x: 540, y: 1200 }, { action: "press", key: "enter" }] });
      expect(response.result).toEqual({ content: [{ type: "text", text: "1. tap: Tapped 540,1200\nStopped before step 2: Another thread is using the phone. Pause phone work until that thread finishes, then read the screen again before acting. Steps before it were done; do not repeat them. Later steps were not performed." }] });
      expect(adbLog()).toEqual(["devices -l", "-s FAKE123 shell input tap 540 1200"]);
    } finally {
      harness.close();
    }
  });

  it("tells the harness that only a batch's first claim may wait for a person", async () => {
    const asked: string[] = [];
    const harness = createServer((request, response) => {
      let body = "";
      request.setEncoding("utf8").on("data", (chunk: string) => { body += chunk; }).on("end", () => {
        asked.push(body);
        response.writeHead(200).end("{}");
      });
    });
    await new Promise<void>((resolve) => harness.listen(0, "127.0.0.1", resolve));
    try {
      const { port } = harness.address() as AddressInfo;
      const claimed = startProxy({ OMB_HARNESS_URL: `http://127.0.0.1:${port}`, OMB_PHONE_TOKEN: "tok" });
      await claimed("batch", { steps: [{ action: "tap", x: 540, y: 1200 }, { action: "wait", seconds: 0 }] });
      expect(asked).toEqual(["{}", '{"wait":false}', '{"wait":false}']);
    } finally {
      harness.close();
    }
  });
});

describe.skipIf(process.platform === "win32")("phone MCP server against the app's phone claim route", () => {
  let home = "";
  beforeAll(() => {
    home = mkdtempSync(join(tmpdir(), "omb-phone-claim-"));
  });
  afterAll(() => {
    rmSync(home, { recursive: true, force: true });
  });

  it("tap_text does not tap when a person takes the phone and hands it back while the saved dump is read", async () => {
    const adb = join(home, "adb");
    writeFileSync(adb, `#!/bin/sh
echo "$*" >> "$(dirname "$0")/adb.log"
case "$*" in
  "devices -l") printf 'List of devices attached\\nUSB123 device product:husky model:Pixel_8 usb:1-2 transport_id:4\\n' ;;
  *"rm -f /data/local/tmp/openmaus-window.xml"*) touch "$(dirname "$0")/read-the-saved-dump"; printf '%s' '<?xml version="1.0"?><hierarchy><node text="Where to?" resource-id="com.ubercab:id/input" class="android.widget.TextView" content-desc="Destination" bounds="[12,100][400,180]" /></hierarchy>' ;;
esac
`);
    chmodSync(adb, 0o755);
    const resources = new TurnResources();
    const hold = createPhoneHold({ onChange: (held) => gate.holdChanged(held) });
    const gate = createPhoneGate({ enabled: () => true, hold, resources, claim: (owner, resource) => resources.claim(resource, owner) });
    const turn = { threadId: "a", generation: "1" };
    let takenAndHandedBack = false;
    const harness = createServer((request, response) => {
      let body = "";
      request.setEncoding("utf8").on("data", (chunk: string) => { body += chunk; }).on("end", () => {
        if (!takenAndHandedBack && existsSync(join(home, "read-the-saved-dump"))) {
          takenAndHandedBack = true;
          hold.take();
          hold.release();
        }
        const gone = new AbortController();
        response.on("close", () => gone.abort());
        void gate.internal({
          method: request.method ?? "", path: new URL(request.url ?? "", "http://127.0.0.1").pathname, res: {} as never, turn, signal: gone.signal,
          json: (_res, status, answer) => { response.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(answer)); },
          requireActive: () => {},
          readBody: async () => JSON.parse(body),
        });
      });
    });
    await new Promise<void>((resolve) => harness.listen(0, "127.0.0.1", resolve));
    const { port } = harness.address() as AddressInfo;
    const env: NodeJS.ProcessEnv = { ...process.env, OMB_ADB_PATH: adb, OMB_HARNESS_URL: `http://127.0.0.1:${port}`, OMB_PHONE_TOKEN: "tok" };
    delete env.PH_ANDROID_SERIAL;
    const server = spawn(MCP_GATE, ["phone"], { env, stdio: ["pipe", "pipe", "ignore"] });
    try {
      const answered = new Promise<{ result: unknown }>((resolve) => createInterface({ input: server.stdout! }).on("line", (line) => resolve(JSON.parse(line))));
      server.stdin!.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "tap_text", arguments: { text: "Where to?" } } })}\n`);

      expect((await answered).result).toEqual({ content: [{ type: "text", text: HANDED_BACK_TEXT }], isError: true });
      expect(takenAndHandedBack).toBe(true);
      expect(readFileSync(join(home, "adb.log"), "utf8")).not.toContain("input");
    } finally {
      server.kill();
      harness.close();
      hold.stop();
    }
  });
});
