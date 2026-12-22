import assert from "node:assert/strict";
import { runInNewContext } from "node:vm";

const [mainScript, cardScript] = process.argv.slice(2);
const origin = "http://127.0.0.1:8799";
const settle = async () => { for (let i = 0; i < 20; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const calls = [], listeners = {}, toCard = [];
let focused = false;

const cardWindow = { ipc: { postMessage: (body) => { const told = JSON.parse(body); hear("pointWindow", { id: cardId, event: "message", told }); } } };
cardWindow.top = cardWindow;
let cardId = null;
const ask = async (name, ...args) => {
  const [first, second] = structuredClone(args);
  calls.push([name, ...args]);
  if (name === "openPointPage") {
    cardId = first;
    runInNewContext(cardScript, { window: cardWindow, location: { origin }, atob, Uint8Array, JSON, Object, Set, Map, String });
    cardWindow.pointCard.listen((message) => toCard.push(message));
  }
  if (name === "tellPointPage") cardWindow.__ombPointTell(first, second);
  return name === "pointTrusted" ? true : null;
};
const hear = (name, told) => { for (const listener of listeners[name] ?? []) listener(told); };
const on = (name) => (listener) => { (listeners[name] ??= []).push(listener); };
const named = (name) => calls.filter(([called]) => called === name);

const { bridge } = runInNewContext(`(${mainScript})`, {
  crypto, URL, AbortSignal, setTimeout, clearTimeout, atob, btoa, Uint8Array, location: { origin, href: `${origin}/` }, document: { hasFocus: () => focused },
  fetch: async () => ({ ok: true, json: async () => ({ features: { pointAndAsk: true } }) }),
})({ ask, on, tell: () => {} }, { texts: { "native.point.allow": "Allow" }, pictures: "/pictures", window: 42 });
await settle();

const helper = named("pointerStart")[0][1];
const line = (value, jpeg = null) => hear("pointerLine", {
  id: helper, line: `${JSON.stringify(value)}\n`, jpeg,
  displays: [{ bounds: { x: 0, y: 0, width: 1440, height: 900 }, workArea: { x: 0, y: 25, width: 1440, height: 875 } }],
});
const sent = () => named("pointerSend").map(([, , text]) => JSON.parse(text));
line({ type: "ready", protocol: 2, accessibility: true, screenRecording: true });
assert.equal(sent().find(({ type }) => type === "pictures").directory, "/pictures");
assert.ok(sent().some(({ type, windows }) => type === "exclude" && windows[0] === 42), "the input is left out of pictures");
hear("pointWindow", { id: cardId, event: "did-finish-load" });

const capture = (id) => ({ type: "capture", id, what: "spot", point: { x: 100, y: 200 }, display: { x: 0, y: 0, width: 1440, height: 900 } });
line(capture(1));
line({ type: "picture", id: 1, file: "/pictures/screen-1-5.jpg", width: 4, height: 2 }, { file: "/pictures/screen-1-5.jpg", bytes: btoa("jpeg") });
await settle();
assert.equal(named("showPointWindow").length, 0, "nothing shows before the page has drawn");
cardWindow.pointCard.size(300, 76);
await settle();
assert.equal(named("showPointWindow").length, 1);
assert.equal(named("focusPointWindow").length, 1);
const told = toCard.map(({ kind }) => kind);
assert.deepEqual(told.filter((kind) => kind !== "access"), ["capture", "picture"]);
assert.equal(String.fromCharCode(...toCard.find(({ kind }) => kind === "picture").value.bytes), "jpeg");
assert.equal(JSON.stringify(named("placePointWindow").at(-1)[1]), JSON.stringify({ x: 82, y: 222, width: 300, height: 76 }));

hear("pointWindow", { id: cardId, event: "blur" });
await settle();
assert.equal(named("hidePointWindow").length, 1, "a click elsewhere closes it");
assert.equal(sent().at(-1).type, "clear");

focused = true;
const taken = [];
bridge.pointCaptures((message) => { taken.push(message.kind); return true; });
line(capture(2));
line({ type: "picture", id: 2, error: "no-access" });
await settle();
assert.deepEqual(taken, ["capture", "picture"], "the window in front takes it");
assert.equal(named("showPointWindow").length, 1);

const state = await bridge.pointAndAsk.state();
assert.equal(JSON.stringify(state), JSON.stringify({ available: true, enabled: true, accessibility: true }));
await bridge.pointAndAsk.set(false);
await settle();
assert.equal(named("pointerEnd").length, 1);
hear("pointerClosed", { id: helper, code: 0 });
process.exit(0);
