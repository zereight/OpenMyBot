// The connected-apps MCP server at an endpoint in this process, for a gate in front of it: the gate reaches it there and
// no connector-proxy process runs behind the gate. A mount's settings do not fit in headers (the tools a bot may use and
// the apps it has connected are up to 32 KB each), so the mount is kept here under its turn's token when the gate is set
// up, and the endpoint finds it by the token the gate sends.
import { connectorMcp } from "./connector-mcp.ts";
import { OWN_MCP_HTTP_PATH } from "./routes/own-mcp-http-path.ts";
import { TOOL_LIMIT_ENV } from "./tool-count-limit.ts";
import { TOOL_SCHEMA_PROFILE_ENV } from "./tool-schema-profile.ts";

type Json = Record<string, unknown>;

export const CONNECTORS_ENDPOINT = "connectors";
const UPSTREAM_PATH = "/api/internal/connectors/mcp";
/** Turns whose mounts are kept: the most recent ones. A turn past them lists its tools unfiltered; every call is still judged by the app. */
const MOST_MOUNTS = 64;

interface Mount {
  env: Record<string, string>;
  answer?: ReturnType<typeof connectorMcp>;
}

const mounts = new Map<string, Mount>();

function keep(token: string, mount: Mount): Mount {
  mounts.delete(token);
  mounts.set(token, mount);
  if (mounts.size > MOST_MOUNTS) mounts.delete(mounts.keys().next().value!);
  return mount;
}

/** A connected-apps mount of this server as its endpoint here, the mount kept for the endpoint to find; null for any
 * other server, or one whose service is not this server's own route. */
export function connectorsAtEndpoint(server: { command: string; args: string[]; env: Record<string, string> }): { url: string; headers: Record<string, string> } | null {
  const harness = server.env.OMB_HARNESS_URL;
  const token = server.env.OMB_CONNECTOR_TOKEN;
  if (!harness || !/^http:\/\/127\.0\.0\.1:\d+$/.test(harness) || !token) return null;
  if (!server.args.some((arg) => /(?:^|[\\/])connector-proxy\.[jt]s$/.test(arg))) return null;
  if (server.env.OMB_CONNECTOR_UPSTREAM_URL !== `${harness}${UPSTREAM_PATH}`) return null;
  if (server.env.OMB_CONNECTOR_UPSTREAM_HEADERS !== JSON.stringify({ authorization: `Bearer ${token}` })) return null;
  keep(token, { env: server.env });
  return { url: `${harness}${OWN_MCP_HTTP_PATH}${CONNECTORS_ENDPOINT}`, headers: { authorization: `Bearer ${token}` } };
}

/** The answer to one frame of the turn that holds `token`, from the session its mount started; `harness` is this server. */
export async function connectorEndpointAnswer(
  frame: Json,
  request: { token: string; harness: string; toolLimit?: string; toolShare?: string; gone?: AbortSignal },
): Promise<unknown> {
  const mount = mounts.get(request.token) ?? keep(request.token, { env: {} });
  // Security: the service is this server's own route and the bearer is the caller's, whatever the mount said.
  mount.answer ??= connectorMcp({
    ...mount.env,
    ...(request.toolLimit === undefined ? {} : { [TOOL_LIMIT_ENV]: request.toolLimit }),
    ...(request.toolShare === undefined ? {} : { [TOOL_SCHEMA_PROFILE_ENV]: request.toolShare }),
    OMB_HARNESS_URL: request.harness,
    OMB_CONNECTOR_UPSTREAM_URL: `${request.harness}${UPSTREAM_PATH}`,
    OMB_CONNECTOR_UPSTREAM_HEADERS: JSON.stringify({ authorization: `Bearer ${request.token}` }),
    OMB_CONNECTOR_TOKEN: request.token,
  });
  let reply: unknown;
  await mount.answer(frame, (message) => { reply = message; }, request.gone);
  return reply;
}
