import assert from "node:assert/strict";
import { runInNewContext } from "node:vm";

const origin = "http://127.0.0.1:8799";
const native = { missing: undefined, unasked: class { static permission = "default"; }, denied: class { static permission = "denied"; } };

for (const [name, Notification] of Object.entries(native)) {
  const window = { Notification, ipc: { postMessage: () => {} }, addEventListener: () => {} };
  window.top = window;
  runInNewContext(process.argv[2], {
    window, location: { origin, href: `${origin}/` }, localStorage: { getItem: () => null, setItem: () => {} },
    document: { addEventListener: () => {}, hasFocus: () => false }, navigator: {}, crypto, URL, AbortSignal,
    setTimeout, clearTimeout, atob, btoa, fetch: async () => ({ ok: false, json: async () => ({}) }),
  });
  assert.equal(window.Notification.permission, "granted", `the web view's own Notification: ${name}`);
  assert.equal(typeof window.ogb.desktopNotifications.show, "function");
}
