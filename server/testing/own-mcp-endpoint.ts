// OpenMyBot's own MCP endpoint on a loopback port of its own, for a test that starts a gate in front of one of
// OpenMyBot's servers: the gate reaches the server there, as it reaches the running app's.
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";

import { json, readBody } from "../harness/http.ts";
import type { RequestAuth } from "../request-auth.ts";
import { ownMcpHttpRoutes } from "../routes/own-mcp-http.ts";

export async function startOwnMcpEndpoint(): Promise<{ url: string; close(): Promise<void> }> {
  const server = createServer(async (req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    await ownMcpHttpRoutes({ req, res, url, path: url.pathname, method: req.method ?? "GET", auth: {} as RequestAuth, json, readBody });
    if (!res.headersSent) json(res, 404, { error: "no such endpoint" });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    url: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }),
  };
}
