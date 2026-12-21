import { containerBridge, runBridgeSetup } from "./computer-bridges.ts";
import { runMcpBridge } from "./mcp-bridge.ts";

runBridgeSetup(containerBridge(process.argv.slice(2), process.env), runMcpBridge);
