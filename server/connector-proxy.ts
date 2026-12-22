// The connected-apps MCP server on stdio, for an engine that starts a command. stdout is the MCP transport: never log there.
import { preservesNumericText } from "./connector-arguments.ts";
import { connectorMcp, type ConnectorSend } from "./connector-mcp.ts";
import { noteToolsListed } from "./mcp-start-clock.ts";
import { LIST_CACHE_ENV, createListFront, listWaitFromEnv, secretValues } from "./mcp-list-front.ts";
import { readStdioLines } from "./stdio-lines.ts";

type Json = Record<string, unknown>;

const answer = connectorMcp(process.env);
/** Claude's mount answers the CLI from this bot's last listing while the real one is read (mcp-list-front.ts). */
const front = createListFront({ file: process.env[LIST_CACHE_ENV], label: "Connected apps", waitMs: listWaitFromEnv(), secrets: secretValues(process.env),
  toClient: (line) => process.stdout.write(`${line}\n`), toServer: (line) => fromClient(line), onListed: () => noteToolsListed("composio") });
const send: ConnectorSend = (message, note) => front.fromServer(JSON.stringify(message), note);

function textResult(id: unknown, text: string, isError = false): Json {
  return { jsonrpc: "2.0", id, result: { content: [{ type: "text", text }], ...(isError ? { isError: true } : {}) } };
}

function fromClient(line: string): void {
  const trimmed = line.trim();
  if (!trimmed) return;
  let message: Json;
  const unsafeContainers = new WeakSet<object>();
  const unsafeArgumentOwners = new WeakSet<object>();
  try {
    message = JSON.parse(trimmed, function (key: string, value: unknown, context?: { source?: string }) {
      const unsafe = typeof value === "number"
        ? context?.source === undefined || !preservesNumericText(context.source, value)
        : value !== null && typeof value === "object" && unsafeContainers.has(value);
      if (unsafe) {
        unsafeContainers.add(this);
        if (key === "arguments") unsafeArgumentOwners.add(this);
      }
      return value;
    }) as Json;
  } catch {
    return;
  }
  if (message.method === "tools/call" && message.params !== null && typeof message.params === "object"
    && unsafeArgumentOwners.has(message.params)) {
    if (message.id !== undefined) send(textResult(message.id,
      'This connected-app call was not sent: an argument contains a numeric literal that cannot be preserved. '
      + 'Send precision-sensitive IDs as JSON strings when the tool schema accepts strings, for example '
      + '{"record_id":"9007199254740993"}; otherwise check the original value before retrying.', true));
    return;
  }
  void answer(message, send);
}
readStdioLines(process.stdin, (line) => front.fromClient(line), () => process.exit(0));
