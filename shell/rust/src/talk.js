export default ({ ask, on, tell, listen }, app) => {
  const randomUUID = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, "0")).join("");
  const { createTalkServer, createTalkSession, replyPreview } = (__TALK_MODULES__)(randomUUID);
  const words = (key) => app.texts[`native.talk.${key}`];
  const labels = { ...app.labels, listening: words("listening"), sending: words("sending"), thinking: words("thinking"), "needs-you": words("needsYou"), "still-working": words("stillWorking") };
  let sink = null, dictating = false, calling = false, hovered = false, quickAsks = app.quickAsks;
  on("talkHover")((over) => { hovered = over; });
  const panel = {
    render: ({ state, text, textCode }) => void ask("talkPanel", {
      state, labels, text: textCode ? app.texts[textCode] : replyPreview(text), dismiss: words("dismiss"), release: words("releaseToSend"),
    }),
    close: () => { hovered = false; void ask("closeTalkPanel"); },
    hovered: () => hovered,
  };
  const session = createTalkSession({
    panel,
    speech: {
      start(asked, options) {
        sink = asked;
        listen(options).catch(() => { if (sink === asked) { sink = null; asked.end({ code: 1, reason: "helper-start-failed" }); } });
      },
      stop(asked) { if (sink === asked) { sink = null; void ask("speechStop"); } },
      finish(asked) { if (sink === asked) void ask("speechFinish"); },
    },
    server: createTalkServer({
      request: (route, init) => fetch(route, init), serverKey: () => app.dataDir,
      prefs: { quickAsksChat: () => quickAsks, setQuickAsksChat: (server, chat) => { quickAsks = chat; void ask("keepQuickAsks", server, chat); } },
    }),
    voiceInUse: () => dictating || calling,
    release: () => app.release,
    openChat: (chat) => {
      void ask("showWindow");
      if (chat) tell("chatLink", `openmausbot://thread/${encodeURIComponent(chat.threadId)}?bot=${encodeURIComponent(chat.botId)}`);
    },
    newSendId: randomUUID,
  });
  on("talkPress")(() => session.press());
  on("talkOpen")(() => session.open());
  on("talkDismiss")(() => session.dismiss());
  const keyed = (state) => { app.release = state.release; return state; };
  return {
    /** The page's own dictation begins, or ends; the talk box gives the microphone up for it. */
    pageListens(listens) {
      dictating = listens;
      const replaced = sink;
      sink = null;
      if (listens) replaced?.replaced();
    },
    /** True when what was heard is the talk box's. */
    hears(kind, told) {
      const asked = sink;
      if (!asked) { if (kind === "end") dictating = false; return false; }
      if (kind === "end") sink = null;
      if (kind === "end") asked.end(told); else asked.transcript(told);
      return true;
    },
    bridge: {
      talkShortcut: {
        state: () => ask("talkShortcut").then(keyed),
        set: (change) => ask("setTalkShortcut", change ?? null).then(keyed),
      },
      callActive: (active) => { calling = active === true; return Promise.resolve(); },
    },
  };
};
