export default ({ ask, on, tell }, app) => {
  const page = Array.from(crypto.getRandomValues(new Uint8Array(8)), (byte) => byte.toString(16).padStart(2, "0")).join("");
  let made = 0, displays = [], trusted = false, hearsCaptures = null, takenBy = null;
  const helpers = new Map(), pictures = new Map(), cards = new Map();
  const emitter = () => {
    const heard = new Map();
    return {
      on: (name, listener) => { heard.set(name, [...(heard.get(name) ?? []), listener]); },
      emit: (name, ...told) => { for (const listener of heard.get(name) ?? []) listener(...told); },
    };
  };
  const { createPointAndAsk } = (__POINT_MODULES__)({
    isAbsolute: (path) => path.startsWith("/"), fileURLToPath: String, addTalkPanel: () => {}, isTalkPanel: () => false,
  });

  const spawn = () => {
    const id = `${page}-${++made}`, helper = emitter(), stdout = emitter();
    helpers.set(id, { helper, stdout });
    ask("pointerStart", id).catch((error) => {
      if (helpers.delete(id)) { helper.emit("error", error); helper.emit("close", 1, null); }
    });
    return {
      on: helper.on, once: helper.on, kill: () => void ask("pointerKill", id),
      stdin: { on: () => {}, write: (line) => void ask("pointerSend", id, line), end: () => void ask("pointerEnd", id) },
      stdout: { on: stdout.on, setEncoding: () => {} }, stderr: { on: () => {}, setEncoding: () => {} },
    };
  };
  on("pointerLine")(({ id, line, jpeg, displays: now }) => {
    displays = now;
    if (jpeg) pictures.set(jpeg.file, Uint8Array.from(atob(jpeg.bytes), (char) => char.charCodeAt(0)));
    helpers.get(id)?.stdout.emit("data", line);
    pictures.clear();
  });
  on("pointerClosed")(({ id, code }) => {
    const closed = helpers.get(id);
    helpers.delete(id);
    closed?.helper.emit("close", code, null);
  });

  // This page as electron/point-route.mjs asks a window about it: its message box may take a capture.
  const ownWindow = { webContents: {
    getURL: () => location.href,
    on: (_name, listener) => { takenBy = listener; },
    send: (_channel, kind, value) => {
      const answer = Promise.resolve().then(() => hearsCaptures?.({ kind, value }) ?? false).catch(() => false);
      if (kind === "capture") void answer.then((taken) => takenBy?.(null, "point:taken", value.id, taken === true));
    },
  } };

  // The shell's one panel, as electron/point-panels.mjs drives a window.
  class PointWindow {
    static getFocusedWindow = () => (document.hasFocus() ? ownWindow : null);
    #id = `${page}-${++made}`;
    #window = emitter();
    #page = emitter();
    #bounds;
    #shown = false;
    #gone = false;
    webContents = {
      on: this.#page.on,
      setWindowOpenHandler: () => {},
      reload: () => void ask("reloadPointPage"),
      send: (channel, value) => {
        const bytes = value?.bytes && btoa(Array.from(value.bytes, (byte) => String.fromCharCode(byte)).join(""));
        void ask("tellPointPage", channel, bytes ? { ...value, bytes } : value ?? null);
      },
    };
    constructor({ width, height }) {
      this.#bounds = { x: 0, y: 0, width, height };
      cards.set(this.#id, this);
    }
    hears(event, told) {
      if (event === "blur") this.#window.emit("blur");
      else if (event === "message") this.#page.emit("ipc-message", null, told.channel, told.value);
      else this.#page.emit(event);
    }
    on(name, listener) { this.#window.on(name, listener); }
    loadURL() { return ask("openPointPage", this.#id); }
    getMediaSourceId() { return `window:${app.window}:0`; }
    setContentProtection() {}
    setAlwaysOnTop() {}
    setVisibleOnAllWorkspaces() {}
    isDestroyed() { return this.#gone; }
    isVisible() { return this.#shown; }
    getBounds() { return this.#bounds; }
    setBounds(bounds) { this.#bounds = bounds; void ask("placePointWindow", bounds); }
    setPosition(x, y) { this.setBounds({ ...this.#bounds, x, y }); }
    showInactive() { this.#shown = true; void ask("showPointWindow"); }
    focus() { void ask("focusPointWindow"); }
    hide() { this.#shown = false; void ask("hidePointWindow"); }
    destroy() {
      if (this.#gone) return;
      this.#gone = true;
      this.#shown = false;
      cards.delete(this.#id);
      void ask("closePointPage");
      this.#window.emit("closed");
    }
  }
  on("pointWindow")(({ id, event, told }) => cards.get(id)?.hears(event, told));

  void ask("pointPageBegan");
  const look = () => ask("pointTrusted").then((now) => { trusted = now; });
  const point = createPointAndAsk({
    BrowserWindow: PointWindow, screen: { getAllDisplays: () => displays }, spawn, ownerPid: 0, env: {}, tmpdir: "",
    request: (route, init) => fetch(route, init), origin: () => location.origin, available: () => true, helperPath: () => "pointer-helper",
    isTrusted: () => { void look(); return trusted; },
    openAccessibility: () => void ask("permOpenSettings", "accessibility"), openScreenRecording: () => void ask("permOpenSettings", "screen"),
    openLink: (link) => { void ask("showWindow"); tell("chatLink", link); },
    t: (key) => app.texts[key], log: (line) => void ask("pointLog", line),
    pictures: { directory: () => app.pictures, take: (file) => pictures.get(file) ?? null, drop: () => {} },
  });
  on("talkPress")(() => point.cancel());
  point.start();
  return { bridge: {
    pointAndAsk: { state: () => look().then(() => point.state()), set: (enabled) => point.set(enabled) },
    pointCaptures: (listener) => { hearsCaptures = listener; return () => { if (hearsCaptures === listener) hearsCaptures = null; }; },
  } };
};
