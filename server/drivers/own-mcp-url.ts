import { harnessMcpTokenEnv } from "../harness-mcp-token.ts";
import { AGENTS_ENV_HEADER, OWN_MCP_HTTP_PATH, TOOL_SHARE_HEADER } from "../routes/own-mcp-http-path.ts";
import { TOOL_LIMIT_ENV, TOOL_LIMIT_HEADER } from "../tool-count-limit.ts";
import { toolListShare } from "../tool-list-budget.ts";
import { TOOL_SCHEMA_PROFILE_ENV } from "../tool-schema-profile.ts";
import { AGENTS_MCP_ENV } from "./agents-mcp-env.ts";

const HARNESS_KINDS = ["browser", "computer", "data", "email", "device"] as const;

/** OpenMyBot's own server behind a stdio proxy, as its HTTP endpoint on this server; null for any other server (the
 * person's, or one wrapped in a tool-selection gate). */
export function ownMcpOverHttp(server: { name?: string; command: string; args: string[]; env: Record<string, string> }): { url: string; headers: Record<string, string> } | null {
  const harness = server.env.OMB_HARNESS_URL;
  if (!harness || !/^http:\/\/127\.0\.0\.1:\d+$/.test(harness)) return null;
  const script = server.args.findIndex((arg) => /(?:^|[\\/])(?:harness-mcp-proxy|agents-proxy)\.[jt]s$/.test(arg));
  if (script < 0) return null;
  if (/agents-proxy\.[jt]s$/.test(server.args[script]!)) {
    const token = server.env.OMB_COMMS_TOKEN;
    if (!token) return null;
    const settings = Object.fromEntries(AGENTS_MCP_ENV.flatMap((key) => server.env[key] === undefined ? [] : [[key, server.env[key]]]));
    return { url: `${harness}${OWN_MCP_HTTP_PATH}agents`, headers: { authorization: `Bearer ${token}`,
      [AGENTS_ENV_HEADER]: Buffer.from(JSON.stringify(settings)).toString("base64url") } };
  }
  const kind = HARNESS_KINDS.find((candidate) => candidate === server.args[script + 1]);
  const token = kind && server.env[harnessMcpTokenEnv(kind)];
  const limit = server.env[TOOL_LIMIT_ENV];
  const share = toolListShare(server.env[TOOL_SCHEMA_PROFILE_ENV]) === undefined ? undefined : server.env[TOOL_SCHEMA_PROFILE_ENV];
  return kind && token ? { url: `${harness}${OWN_MCP_HTTP_PATH}${kind}`,
    headers: { authorization: `Bearer ${token}`, ...(limit === undefined ? {} : { [TOOL_LIMIT_HEADER]: limit }), ...(share === undefined ? {} : { [TOOL_SHARE_HEADER]: share }) } } : null;
}
