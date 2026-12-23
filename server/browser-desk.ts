/**
 * The bots' browsers for the Rust server (server/rust/src/browser.rs), which starts this program at the first use of a
 * browser and passes it what a bot's turn calls and what the Browser panel asks. It ends when its standard input closes,
 * or once no browser has run for a while. Security: it answers on loopback only to the secret on its first input line;
 * who may ask is judged by the Rust server before anything is passed on.
 */
import { timingSafeEqual } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

import { browserRestartRefusal } from "./browser-live.ts";
import { BROWSER_UPLOAD_TOOL } from "./browser-runtime.ts";
import { stepContext } from "./browser-steps.ts";
import { BrowserUploadRefusal, uploadableFiles } from "./browser-upload.ts";
import { DATA_DIR, loadConfig } from "./config.ts";
import { createBrowserHost } from "./host/browser.ts";
import { browserResource, createBrowserSeats } from "./host/browser-seats.ts";
import { createBrowserViewerRoutes } from "./routes/browser-viewers.ts";
import { PASS } from "./routes/pass.ts";
import { createUpgrades } from "./routes/upgrades.ts";
import type { BotRecord } from "./store.ts";
import { TurnResources, type TurnOwner } from "./turn-resources.ts";

export const DESK_SECRET_HEADER = "x-omb-desk";
export const DESK_BOT_HEADER = "x-omb-desk-bot";
const BODY_MAX = 2 * 1024 * 1024;
const CALL_WAIT_MS = 30_000;
const ACT_WITHIN_MS = 5_000;
const UNUSED_MS = 60_000;

type DeskBot = Pick<BotRecord, "id" | "name" | "browserProfile" | "recordBrowserSteps">;
interface DeskCall {
  bot: DeskBot;
  turn: TurnOwner;
  roots: string[];
  names: Record<string, string>;
  params: { name: string; arguments?: Record<string, unknown> };
}

const refusal = (text: string) => ({ isError: true, content: [{ type: "text", text }] });

export function createBrowserDesk(secret: string) {
  const stored = loadConfig();
  const cfg = { ...stored, browserEngine: { ...stored.browserEngine, engine: "chrome" as const, surface: "stream" as const } };
  const bots = new Map<string, DeskBot>();
  const turns = new Map<string, string>();
  const over = new Set<string>();
  const resources = new TurnResources();
  const active = (turn: TurnOwner) => turns.get(turn.threadId) === turn.generation;
  const host = createBrowserHost({
    cfg, language: () => cfg.language, turnResources: resources, activeInternalGenerationByThread: turns,
    store: () => ({
      get bots() { return [...bots.values()] as BotRecord[]; },
      bot: (id) => (bots.get(id) ?? null) as BotRecord | null,
      botByThread: () => null,
    }),
    mintInternalCapability: () => { throw new Error("a turn reaches this program through the Rust server only"); },
    DESKTOP_MANAGED: true, CLOUD_HOME: null, PORT: 0,
  });
  const seats = createBrowserSeats({
    resources, active, claim: (owner, resource) => active(owner) && resources.claim(resource, owner),
    working: (session) => host.browserRuntime.working(session), holderOf: () => ({}), language: () => cfg.language,
    row: () => undefined, waitStarted: () => undefined, waitEnded: () => undefined,
    callWaitMs: CALL_WAIT_MS, actWithinMs: ACT_WITHIN_MS,
  });

  async function call({ bot, turn, roots, names, params }: DeskCall, signal: AbortSignal): Promise<unknown> {
    if (over.has(turn.generation)) return refusal("This turn is over.");
    bots.set(bot.id, bot);
    turns.set(turn.threadId, turn.generation);
    const browser = await host.browserIntegration(bot.id, bot.browserProfile);
    if (!browser) return refusal("This bot's browser profile needs the person's own Chrome, which this app cannot use. Ask them to choose another profile in the Browser panel.");
    const refused = await seats.take(turn, browser.session, signal);
    if (refused) return refusal(refused);
    let given = params;
    if (params.name === BROWSER_UPLOAD_TOOL) {
      const asked = params.arguments?.files;
      const upload = uploadableFiles(asked, roots);
      if ("error" in upload) return refusal(upload.error);
      const wanted = asked as string[];
      try {
        const files = await host.uploadPaths(upload.files.map((file, at) => ({ file, name: names[wanted[at]!] ?? null })), browser.session, browser.spec);
        given = { ...params, arguments: { ...params.arguments, files } };
      } catch (error) {
        if (error instanceof BrowserUploadRefusal) return refusal(error.message);
        throw error;
      }
    }
    try {
      return await host.browserRuntime.agentRpc(browser.session, browser.spec, "tools/call", given, () => {
        if (signal.aborted || !active(turn) || !resources.claim(browserResource(browser.session), turn)) throw new Error("this turn no longer has the browser");
      }, stepContext(bot, turn, () => turn.generation));
    } finally {
      if (active(turn)) seats.used(turn, browser.session);
    }
  }

  function release(turn: TurnOwner): void {
    over.add(turn.generation);
    if (active(turn)) turns.delete(turn.threadId);
    resources.release(turn);
  }

  const upgrades = createUpgrades();
  const viewers = createBrowserViewerRoutes({
    upgrades, viewers: host.browserLive, dataDir: DATA_DIR, person: () => "local-owner", audience: () => "team",
    browser: async (id) => {
      const bot = bots.get(id)!;
      const browser = await host.browserIntegration(id, bot.browserProfile);
      return browser ? { botId: id, session: browser.session, spec: browser.spec } : { status: 503, error: "This browser profile needs your own Chrome, which this app cannot use. Choose another profile." };
    },
    authorize: async () => null,
    current: (id, session) => host.currentBrowserSession(id, bots.get(id)?.browserProfile) === session,
    restartRefusal: (session) => browserRestartRefusal(host.browserRuntime.interrupted(session), resources.free(browserResource(session)) ? [] : [{ waitingOnBrowser: false }]),
  });

  const json = (res: ServerResponse, status: number, body: unknown) => {
    const text = JSON.stringify(body);
    res.writeHead(status, { "content-type": "application/json", "content-length": Buffer.byteLength(text) }).end(text);
  };
  async function readBody(req: IncomingMessage, max = BODY_MAX) {
    const chunks: Buffer[] = [];
    let bytes = 0;
    for await (const chunk of req as AsyncIterable<Buffer>) {
      bytes += chunk.length;
      if (bytes > max) throw Object.assign(new Error("request body too large"), { status: 413 });
      chunks.push(chunk);
    }
    return bytes ? JSON.parse(Buffer.concat(chunks).toString("utf8")) : {};
  }
  const own = Buffer.from(secret);
  function known(req: IncomingMessage): boolean {
    const shown = Buffer.from(String(req.headers[DESK_SECRET_HEADER] ?? ""));
    return shown.length === own.length && timingSafeEqual(shown, own);
  }

  let working = 0;
  async function route(req: IncomingMessage, res: ServerResponse): Promise<unknown> {
    if (!known(req)) return json(res, 403, { error: "forbidden" });
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    const path = url.pathname, method = req.method ?? "GET";
    if (method === "POST" && path === "/desk/call") {
      const gone = new AbortController();
      res.once("close", () => { if (!res.writableEnded) gone.abort(); });
      return json(res, 200, await call(await readBody(req), gone.signal));
    }
    if (method === "POST" && path === "/desk/release") {
      release(await readBody(req));
      return json(res, 200, {});
    }
    if (method === "POST" && path === "/desk/changed") {
      const bot = await readBody(req) as DeskBot;
      bots.set(bot.id, bot);
      host.browserLive.closeForBot(bot.id);
      if (bot.browserProfile !== "guest") await host.forgetTemporaryBrowser(bot.id);
      return json(res, 200, {});
    }
    if (method === "POST" && path === "/desk/erase") {
      const { id } = await readBody(req) as { id: string };
      host.browserLive.closeForBot(id);
      await host.forgetTemporaryBrowser(id);
      const erased = await host.eraseDeletedBrowser({ type: "openmausbot:browser-bot-deleted", requestId: "deleted", botId: id });
      bots.delete(id);
      return json(res, erased ? 200 : 500, erased ? {} : { error: "the browser's saved sign-ins could not be erased" });
    }
    if (method === "GET" && path === "/api/browser-chrome/status") return json(res, 200, await host.chromeUpdater.status({ forceCheck: url.searchParams.get("refresh") === "1" }));
    if (method === "POST" && path === "/api/browser-chrome/update") {
      const update = host.chromeUpdater.startUpdate();
      return !update.started && update.conflict ? json(res, 409, { ...update.status, error: update.conflict }) : json(res, 202, update.status);
    }
    const bot = JSON.parse(decodeURIComponent(String(req.headers[DESK_BOT_HEADER] ?? "null"))) as DeskBot | null;
    if (bot) {
      bots.set(bot.id, bot);
      if (await viewers({ req, res, url, path, method, auth: { kind: "loopback" }, json, readBody } as Parameters<typeof viewers>[0]) !== PASS) return undefined;
    }
    return json(res, 404, { error: "not found" });
  }
  async function handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
    working++;
    (req.headers.upgrade ? req.socket : res).once("close", () => { working--; });
    try {
      await route(req, res);
    } catch (error) {
      if (res.headersSent) { res.destroy(); return; }
      json(res, (error as { status?: number }).status ?? 500, { error: error instanceof Error ? error.message : String(error) });
    }
  }
  const server = createServer((req, res) => { void handle(req, res); });
  upgrades.attach(server, handle);

  return {
    server,
    unused: () => working === 0 && turns.size === 0 && host.browserOwners().length === 0,
    async close(): Promise<void> {
      host.browserLive.closeAll({ stopping: true });
      upgrades.close();
      server.close();
      server.closeAllConnections();
      await Promise.all([...host.temporaryBrowserSessions.keys()].map((id) => host.forgetTemporaryBrowser(id)));
      await host.browserRuntime.closeAll();
    },
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const input = createInterface({ input: process.stdin });
  const lines = input[Symbol.asyncIterator]();
  const { value: secret } = await lines.next();
  if (typeof secret !== "string" || secret.length < 32) {
    console.error("browser-desk: the first input line must be a secret of 32 characters or more");
    process.exit(2);
  }
  const desk = createBrowserDesk(secret);
  let ending = false;
  const end = () => {
    if (ending) return;
    ending = true;
    void desk.close().catch((error) => console.error("browser-desk: a browser did not close:", error)).finally(() => process.exit(0));
  };
  input.once("close", end);
  process.once("SIGTERM", end);
  let idle = false;
  setInterval(() => {
    const unused = desk.unused();
    if (unused && idle) end();
    idle = unused;
  }, UNUSED_MS).unref();
  desk.server.listen(0, "127.0.0.1", () => { console.log(JSON.stringify({ port: (desk.server.address() as AddressInfo).port })); });
}
