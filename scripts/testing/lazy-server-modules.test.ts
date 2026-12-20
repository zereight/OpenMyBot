// One static import anywhere makes esbuild run the module when the bundle loads, so each of these stays a first-use import.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";
import { expect, it } from "vitest";

const ROOT = new URL("../../", import.meta.url);
const ENGINE_MODULES = ["server/procs.ts", "server/store.ts", "server/index.ts"];
const FIRST_USE_ONLY = /^\s*import\s+(?!type\b)[^;]*?from\s+["'](tar|undici|@hpke\/core)["']/m;

it("the server loads tar, undici and the phone-secret cipher at first use", () => {
  const files = execFileSync("git", ["ls-files", "server", "shared", "packages"], { cwd: ROOT, encoding: "utf8" }).split("\n")
    .filter((file) => file.endsWith(".ts") && !file.includes(".test.") && !file.includes("/testing/"));
  expect(files.filter((file) => FIRST_USE_ONLY.test(readFileSync(new URL(file, ROOT), "utf8")))).toEqual([]);
});

it("mcp-gate, started once per MCP server of a turn, loads none of the server's engine modules", async () => {
  const gate = await build({ entryPoints: [fileURLToPath(new URL("server/mcp-gate.ts", ROOT))], bundle: true, platform: "node", format: "esm", write: false, metafile: true, logLevel: "silent" });
  const loaded = Object.keys(gate.metafile.inputs).filter((file) => ENGINE_MODULES.some((module) => file.endsWith(module)));
  expect(loaded, "server/procs.ts alone pulls about 400 server modules and 40 MB into every gate process: "
    + "import a leaf module instead (server/proc-descendants.ts holds the process-tree helpers), or move the one function needed into one").toEqual([]);
});
