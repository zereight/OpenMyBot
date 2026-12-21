import { runBridgeSetup, vpsBridge } from "./computer-bridges.ts";
import { runMcpBridge } from "./mcp-bridge.ts";

void vpsBridge(process.argv.slice(2), process.env).then((ready) => runBridgeSetup(ready, runMcpBridge));
