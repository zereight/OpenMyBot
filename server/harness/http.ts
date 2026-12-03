import type { FileHandle } from "node:fs/promises";
import type { IncomingMessage, OutgoingHttpHeaders, ServerResponse } from "node:http";
import type { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";

import { sendTunnelJson } from "./tunnel-gzip.ts";

export { gzipTunnelReplies } from "./tunnel-gzip.ts";

const jsonHooks = new WeakMap<ServerResponse, (body: unknown) => unknown>();
const parsedBodies = new WeakMap<IncomingMessage, unknown>();

/** Every JSON body sent on this response passes through `hook` (it may return a narrowed copy); later hooks run after earlier ones. */
export function onJsonBody(res: ServerResponse, hook: (body: unknown) => unknown): void {
  const previous = jsonHooks.get(res);
  jsonHooks.set(res, previous ? (body) => hook(previous(body)) : hook);
}

export function parsedBodyOf(req: IncomingMessage): unknown {
  return parsedBodies.get(req);
}

const bodyChecks = new WeakMap<IncomingMessage, (body: unknown) => { status: number; error: string } | null>();

/** Every JSON body read from this request passes `check` first: a refusal fails the read with its status, so the route
 * answers it as it answers a body it cannot read. Earlier checks run first. */
export function onParsedBody(req: IncomingMessage, check: (body: unknown) => { status: number; error: string } | null): void {
  const previous = bodyChecks.get(req);
  bodyChecks.set(req, previous ? (body) => previous(body) ?? check(body) : check);
}

export function json(res: ServerResponse, status: number, body: unknown) {
  const hook = jsonHooks.get(res);
  const data = JSON.stringify(hook ? hook(body) : body);
  const headers = { "content-type": "application/json" };
  if (sendTunnelJson(res, status, headers, data)) return;
  res.writeHead(status, headers);
  res.end(data);
}

/** Streams `[start, end]` from an open FileHandle to `res` without leaking errors after headers are sent. Closes `handle` before
 * ending the response because Windows cannot delete a file that is still open; the caller's own close is then a no-op. */
export async function streamFileHandle(
  res: ServerResponse,
  handle: FileHandle,
  options: {
    status: number;
    headers: OutgoingHttpHeaders;
    start: number;
    end: number;
    headOnly?: boolean;
  },
): Promise<void> {
  if (res.destroyed || res.writableEnded) return;
  let stream: Readable | undefined;
  try {
    res.writeHead(options.status, options.headers);
    if (!options.headOnly && options.end >= options.start) {
      stream = handle.createReadStream({ start: options.start, end: options.end, autoClose: false });
      await pipeline(stream, res, { end: false });
    }
    await handle.close();
    res.end();
  } catch {
    stream?.destroy();
    if (!res.destroyed) res.destroy();
  }
}

export function readBody(req: IncomingMessage, limit = 1_000_000): Promise<any> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let bytes = 0;
    let done = false;
    const fail = (status: number, msg: string) => {
      if (done) return;
      done = true;
      const err = Object.assign(new Error(msg), { status });
      reject(err);
    };
    req.on("data", (c) => {
      if (done) return;
      bytes += typeof c === "string" ? Buffer.byteLength(c) : c.length;
      if (bytes > limit) {
        // Keep draining but stop retaining attacker-controlled bytes; destroying the request would lose the 413.
        return fail(413, "body too large");
      }
      chunks.push(typeof c === "string" ? Buffer.from(c) : c);
    });
    req.on("end", () => {
      if (done) return;
      // Decode once: a character split across two chunks turns into U+FFFD when each is decoded alone.
      const data = Buffer.concat(chunks).toString("utf8");
      let body: any;
      try {
        body = data ? JSON.parse(data) : {};
      } catch {
        return fail(400, "invalid JSON body");
      }
      try {
        const refused = bodyChecks.get(req)?.(body);
        if (refused) return fail(refused.status, refused.error);
        done = true;
        parsedBodies.set(req, body);
        resolve(body);
      } catch (error) {
        done = true;
        reject(error);
      }
    });
    req.on("error", (e) => fail(400, e instanceof Error ? e.message : String(e)));
  });
}
