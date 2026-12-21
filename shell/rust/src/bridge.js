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
  window.ogb = {
    platform: "darwin",
    confirm: (message) => ask("confirm", message),
    getCapabilities: () => ask("capabilities"),
    onCapabilitiesChanged: never,
    localControl: { status: absent("Local control"), enable: absent("Local control"), disable: absent("Local control"), retry: absent("Local control") },
    beginScreenPreviewIntent: () => false,
    screenFrame: () => Promise.resolve(null),
    speechStart: absent("Dictation"),
    speechStop: () => Promise.resolve(),
    onSpeechTranscript: never,
    onSpeechEnd: never,
    permStatus: () => Promise.resolve({ mic: "unknown", pageMic: "refused" }),
    permRequestMic: () => Promise.resolve(false),
    permOpenSettings: (pane) => ask("permOpenSettings", pane),
    openExternal: (url) => ask("openExternal", url),
    pickFolder: (current) => ask("pickFolder", current),
    setCredential: () => Promise.reject(new Error("Saved keys are read-only in this shell; change them in the desktop app")),
  };
})();
