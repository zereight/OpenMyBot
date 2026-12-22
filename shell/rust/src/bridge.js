(() => {
  if (window.top !== window || location.origin !== "__ORIGIN__") return;
  const waiting = new Map();
  let last = 0;
  const ask = (name, ...args) => new Promise((resolve, reject) => {
    waiting.set(++last, { resolve, reject });
    window.ipc.postMessage(JSON.stringify({ id: last, name, args }));
  });
  Object.defineProperty(window, "__ombShellAnswer", {
    value(id, ok, value) {
      const asked = waiting.get(id);
      waiting.delete(id);
      if (ok) asked?.resolve(value);
      else asked?.reject(new Error(value));
    },
  });
  const absent = (what) => () => Promise.reject(new Error(`${what} is not available in this shell`));
  const never = () => () => {};
  const opened = new Set();
  let unheard = null;
  Object.defineProperty(window, "__ombShellNotificationOpened", {
    value(target) {
      if (!opened.size) unheard = target;
      for (const listener of opened) listener(target);
    },
  });
  // WKWebView has no Notification, and the page shows nothing without one that says it may.
  const notifications = __NOTIFICATIONS__ && {
    show: (note) => ask("notify", note),
    status: () => ask("notificationStatus"),
    test: (note) => ask("notificationTest", note),
    openSettings: () => ask("notificationSettings"),
    onOpen: (listener) => {
      opened.add(listener);
      if (unheard) listener(unheard);
      unheard = null;
      return () => opened.delete(listener);
    },
  };
  if (notifications && typeof window.Notification === "undefined") {
    window.Notification = class { static permission = "granted"; static requestPermission = () => Promise.resolve("granted"); };
  }
  const createSpeechTranscript = __SPEECH_TRANSCRIPT__;
  const dictates = __DICTATES__;
  const heard = { line: new Set(), end: new Set() };
  let transcript = createSpeechTranscript();
  Object.defineProperty(window, "__ombShellSpeech", {
    value(kind, body) {
      const told = kind === "line" ? transcript(body) : body;
      for (const listener of heard[kind]) listener(told);
    },
  });
  const hear = (kind) => (listener) => {
    heard[kind].add(listener);
    return () => heard[kind].delete(listener);
  };
  window.ogb = {
    platform: "darwin",
    confirm: (message) => ask("confirm", message),
    getCapabilities: () => ask("capabilities"),
    onCapabilitiesChanged: never,
    localControl: { status: absent("Local control"), enable: absent("Local control"), disable: absent("Local control"), retry: absent("Local control") },
    beginScreenPreviewIntent: () => false,
    screenFrame: () => Promise.resolve(null),
    speechStart: dictates
      ? (options) => { transcript = createSpeechTranscript(); return ask("speechStart", options ?? null); }
      : absent("Dictation"),
    speechStop: () => (dictates ? ask("speechStop") : Promise.resolve()),
    speechFinish: () => (dictates ? ask("speechFinish") : Promise.resolve()),
    onSpeechTranscript: hear("line"),
    onSpeechEnd: hear("end"),
    permStatus: () => ask("permStatus"),
    permRequestMic: () => (notifications ? ask("permRequestMic") : Promise.resolve(false)),
    permOpenSettings: (pane) => ask("permOpenSettings", pane),
    openExternal: (url) => ask("openExternal", url),
    setUnreadCount: (count) => { void ask("unreadCount", count); },
    ...(notifications && { desktopNotifications: notifications }),
    ...(__PHONES__ && { companion: Object.fromEntries([
      "state", "start", "stop", "keepAwake", "refreshTailscale", "probeTailscale", "setTailscale", "setTailscaleComputers",
      "setRoute", "dismissNotice", "pairing", "renewPairing", "cloudDesktop", "browserControl", "revoke", "routes",
    ].map((name) => [name, (...args) => ask("companion", name, ...args)])) }),
    pickFolder: (current) => ask("pickFolder", current),
    setCredential: (name, value, options) => ask("setCredential", name, value, options),
  };
})();
