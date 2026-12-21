import { localComputerBridge, runBridgeSetup } from "./computer-bridges.ts";
import { runMcpBridge } from "./mcp-bridge.ts";

runBridgeSetup(localComputerBridge(process.env), runMcpBridge);
