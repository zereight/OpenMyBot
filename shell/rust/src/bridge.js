(() => {
  if (window.top !== window || location.origin !== "__ORIGIN__") return;
  const brought = __PAGE_SETTINGS__;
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
  if (brought && !localStorage.getItem("omb-shell-settings-brought")) {
    for (const [name, value] of Object.entries(brought)) if (localStorage.getItem(name) === null) localStorage.setItem(name, value);
    localStorage.setItem("omb-shell-settings-brought", "1");
  }
  if (brought) void ask("pageSettingsBrought");
  const absent = (what) => () => Promise.reject(new Error(`${what} is not available in this shell`));
  const never = () => () => {};
  const events = new Map();
  const event = (name) => events.get(name) ?? events.set(name, { listeners: new Set(), unheard: [] }).get(name);
  const tell = (name, told) => {
    const { listeners, unheard } = event(name);
    if (!listeners.size) unheard.splice(0, 1, told);
    for (const listener of listeners) listener(told);
  };
  Object.defineProperty(window, "__ombShellTell", { value: tell });
  const on = (name) => (listener) => {
    const { listeners, unheard } = event(name);
    listeners.add(listener);
    for (const told of unheard.splice(0)) listener(told);
    return () => listeners.delete(listener);
  };
  // WKWebView has no Notification, and the page shows nothing without one that says it may.
  const notifications = __NOTIFICATIONS__ && {
    show: (note) => ask("notify", note),
    status: () => ask("notificationStatus"),
    test: (note) => ask("notificationTest", note),
    openSettings: () => ask("notificationSettings"),
    onOpen: on("notification"),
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
      if (talk?.hears(kind, told)) return;
      for (const listener of heard[kind]) listener(told);
    },
  });
  const listen = (options) => { transcript = createSpeechTranscript(); return ask("speechStart", options ?? null); };
  const hear = (kind) => (listener) => {
    heard[kind].add(listener);
    return () => heard[kind].delete(listener);
  };
  const app = __DESKTOP__;
  let { analytics, language } = app ?? {};
  let dropping = [];
  on("dropping")((paths) => { dropping = paths; });
  const desktop = app && {
    app: { version: app.version, ownPage: true },
    approvals: { setMode: (botId, mode, options) => ask("setApprovalMode", botId, mode, options ?? null) },
    revealInFolder: (path) => ask("revealInFolder", path),
    openFolder: (path) => ask("openFolder", path),
    openLogsFolder: () => ask("openLogsFolder"),
    openHtmlInBrowser: (source, name) => ask("openHtmlInBrowser", source, name),
    copyText: (text) => ask("copyText", text),
    openInstallTerminal: (command) => ask("openInstallTerminal", command),
    openAtLogin: { state: () => ask("openAtLogin"), set: (on) => ask("setOpenAtLogin", on === true) },
    alwaysOnHome: { state: () => ask("alwaysOnHome"), set: (on) => ask("setAlwaysOnHome", on === true) },
    routines: { wakeState: () => ask("routineWake"), keepAwake: (on) => ask("setRoutineWake", on === true) },
    credentialStore: { unreadable: () => ask("savedKeysUnreadable"), reset: () => ask("resetSavedKeys") },
    pickSkillFolder: () => ask("pickSkillFolder"),
    exportDiagnostics: () => ask("exportDiagnostics"),
    relaunch: () => ask("relaunch"),
    ...(app.updates && { updater: {
      check: () => ask("checkForUpdate"),
      install: () => ask("installUpdate"),
      onState: (listener) => {
        void ask("updateState").then(listener);
        return on("updater")(listener);
      },
    } }),
    desktopNotices: { state: () => ask("notices"), seen: (id) => ask("noticeSeen", String(id)), shown: () => Promise.resolve(false) },
    desktopAnalytics: {
      enabled: () => analytics,
      set: (on) => { analytics = on === true; return ask("chooseUsageData", analytics); },
      id: () => (analytics === false ? null : app.analyticsId),
    },
    desktopLanguage: {
      choice: () => language,
      set: (chosen) => { language = chosen; return ask("chooseLanguage", chosen); },
      onChange: never,
      shown: () => {},
    },
    onChatLink: on("chatLink"),
    onPackageInstall: on("package"),
    onOpenAppSettings: on("settings"),
    // A page never learns where a file is. The shell hears it as the drag comes in, before the page is given the files.
    getPathForFile: (file) => dropping.find((path) => path.split("/").pop() === file.name.normalize("NFC") || path.endsWith(`/${file.name}`)) ?? "",
  };
  const talk = dictates && app?.talk ? (__TALK__)({ ask, on, tell, listen }, app.talk) : null;
  const point = app?.point ? (__POINT__)({ ask, on, tell }, app.point) : null;
  const previews = () => typeof navigator.mediaDevices?.getDisplayMedia === "function";
  const capabilities = async () => {
    const told = await ask("capabilities");
    return previews() ? { ...told, screenPreview: { available: true, interaction: "portal-picker" } } : told;
  };
  const beside = {
    localApps: { openWindow: (id) => ask("openAppWindow", id), openChat: (link) => ask("openAppChat", link) },
    ...(app && {
      desktopViewer: {
        open: (url, title, contextId) => ask("openViewer", url, title, contextId ?? null),
        close: (contextId) => ask("closeViewer", contextId),
        currentState: () => ask("viewer"),
        onState: on("viewer"),
      },
      desktopWorkspace: {
        open: (input) => ask("openPane", input),
        layout: (items) => ask("layoutPanes", items),
        setInteractive: (contextId) => ask("takePane", contextId ?? null),
        close: (contextId) => ask("closePane", contextId ?? null),
        onState: on("pane"),
      },
      browserCookies: {
        sources: () => ask("cookieSources"),
        offer: (input) => ask("cookieOffer", input),
        import: (input) => ask("cookieImport", input),
      },
      androidDevice: {
        status: () => ask("phoneStatus"),
        frame: (serial) => ask("phoneFrame", serial),
        input: (serial, payload) => ask("phoneInput", serial, payload).then(() => undefined),
      },
      appInstall: {
        install: ({ iconPng, ...input }) => ask("installApp", { ...input, ...(iconPng && { iconPng: btoa(Array.from(iconPng, (byte) => String.fromCharCode(byte)).join("")) }) }),
        ...Object.fromEntries(["uninstall", "addToDesktop", "removeFromDesktop", "list", "cleanup"].map((name) => [name, (given) => ask("appLaunchers", name, given ?? null)])),
      },
    }),
  };
  window.ogb = {
    ...desktop,
    ...beside,
    ...talk?.bridge,
    ...point?.bridge,
    beginScreenPreviewIntent: previews,
    platform: "darwin",
    confirm: (message) => ask("confirm", message),
    getCapabilities: capabilities,
    onCapabilitiesChanged: (listener) => {
      let known = null;
      const look = async () => {
        const now = await capabilities();
        const text = JSON.stringify(now);
        if (known !== null && known !== text) listener(now);
        known = text;
      };
      void look();
      const timer = setInterval(look, 15_000);
      return () => clearInterval(timer);
    },
    localControl: { status: absent("Local control"), enable: absent("Local control"), disable: absent("Local control"), retry: absent("Local control") },
    screenFrame: () => Promise.resolve(null),
    speechStart: dictates
      ? (options) => { talk?.pageListens(true); return listen(options); }
      : absent("Dictation"),
    speechStop: () => { talk?.pageListens(false); return dictates ? ask("speechStop") : Promise.resolve(); },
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
    ].map((name) => [name, (...args) => ask("companion", name, ...args)])),
    companionAccount: Object.fromEntries(["state", "requestCode", "verifyCode", "retry", "prepare", "signOut"].map((name) => [name, (...args) => ask("companionAccount", name, ...args)])) }),
    pickFolder: (current) => ask("pickFolder", current),
    setCredential: (name, value, options) => ask("setCredential", name, value, options),
  };
})();
