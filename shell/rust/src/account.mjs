const [, tools, version] = process.argv;
const [{ createCompanionAccountService, resolveCompanionControlPlaneURL }, { createControlPlaneClient }, { createInterface }, { randomUUID }, { hostname }] = await Promise.all([
  import(`${tools}/companion-account-service.mjs`), import(`${tools}/control-plane-client.mjs`), import("node:readline"), import("node:crypto"), import("node:os"),
]);
const IDLE_MS = 10 * 60_000;
const say = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);
const kept = new Map();
let document = {}, writes = 0, busy = 0, idle = null;
const rest = () => {
  clearTimeout(idle);
  if (!busy) idle = setTimeout(() => process.exit(0), IDLE_MS);
};
const baseURL = resolveCompanionControlPlaneURL({ isPackaged: true });
const service = createCompanionAccountService({
  client: baseURL ? createControlPlaneClient({ baseURL }) : null,
  readCredentials: () => document,
  updateCredentials: async (change) => {
    const next = change(document);
    const changed = Object.fromEntries([...new Set([...Object.keys(document), ...Object.keys(next)])]
      .filter((name) => document[name] !== next[name]).map((name) => [name, next[name] ?? null]));
    if (!Object.keys(changed).length) return;
    const write = ++writes;
    await new Promise((resolve, reject) => {
      kept.set(write, (error) => (error ? reject(new Error(error)) : resolve()));
      say({ write, changed });
    });
    document = next;
  },
  identity: { name: [...hostname()].filter((char) => char >= " " && char !== "\x7f").join("").trim().slice(0, 80) || "This computer", platform: "darwin", appVersion: version.slice(0, 64) },
  newClientInstanceId: randomUUID,
  // Phones reach this app over the relay: it asks for no address of its own on the web.
  onDemand: true, managedEndpointNeeded: async () => false, relay: { capable: () => true, legacyDevices: async () => null },
  log: (line) => console.error(`omb-shell: ${line}`),
});
const operations = new Set(["state", "requestCode", "verifyCode", "retry", "prepare", "signOut"]);
const lines = createInterface({ input: process.stdin });
lines.on("line", async (line) => {
  const { id, name, args = [], saved, write, error } = JSON.parse(line);
  if (write) { kept.get(write)?.(error); kept.delete(write); return; }
  if (saved) document = saved;
  if (!id) return;
  busy += 1;
  rest();
  try {
    if (!operations.has(name)) throw new Error(`${name} is not available in this shell`);
    say({ id, value: await service[name](...args) });
  } catch (failed) {
    say({ id, error: failed.message });
  }
  busy -= 1;
  rest();
});
lines.on("close", () => process.exit(0));
rest();
