// Bundles what the app ships beside its Rust server (scripts/package-rust-shell.mjs): the bots' browsers and Pi's
// extension. The packaged app has no node_modules.
import { build } from "esbuild";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import { serverLocalePlugin } from "./server-locale-plugin.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const server = join(root, "server");
const outdir = join(root, "dist-server");

rmSync(outdir, { recursive: true, force: true });

// yaml's Node export is CommonJS with dynamic requires that cannot run once
// inlined into ESM; its browser export is the same parser without them.
const yamlEsmPlugin = {
  name: "yaml-esm",
  setup(build) {
    build.onResolve({ filter: /^yaml$/ }, () => ({
      path: join(root, "node_modules", "yaml", "browser", "index.js"),
    }));
  },
};

await build({
  entryPoints: [join(server, "browser-desk.ts")],
  bundle: true,
  platform: "node",
  target: "node20",
  format: "esm",
  outbase: server,
  outdir,
  minifyWhitespace: true,
  minifySyntax: true,
  // Node prints a whole source line with an uncaught error, so no line may be long.
  lineLimit: 500,
  logLevel: "info",
  plugins: [yamlEsmPlugin, serverLocalePlugin],
  // ws is CommonJS and requires Node's own modules, which an ESM bundle reaches only through a require of its own.
  banner: {
    js: 'import { createRequire as __ombCreateRequire } from "node:module";\nconst require = __ombCreateRequire(import.meta.url);',
  },
});

// Pi loads this through its own jiti and supplies TypeBox, so that stays external and the file stays .ts.
mkdirSync(join(outdir, "drivers"), { recursive: true });
await build({
  entryPoints: [join(server, "drivers", "pi-mcp-extension.ts")],
  bundle: true,
  platform: "node",
  target: "node24",
  format: "esm",
  outfile: join(outdir, "drivers", "pi-mcp-extension.ts"),
  external: ["typebox"],
});

writeFileSync(join(outdir, "package.json"), `${JSON.stringify({ type: "module" })}\n`);
