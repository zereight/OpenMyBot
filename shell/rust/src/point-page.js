export default () => {
  if (window.top !== window || location.origin !== "__ORIGIN__") return;
  const heard = new Map();
  const ipcRenderer = {
    on: (channel, listener) => { heard.set(channel, listener); },
    send: (channel, value) => window.ipc.postMessage(JSON.stringify({ channel, value })),
  };
  const contextBridge = { exposeInMainWorld: (name, bridge) => { window[name] = bridge; } };
  Object.defineProperty(window, "__ombPointTell", {
    value(channel, value) {
      const bytes = value?.bytes && Uint8Array.from(atob(value.bytes), (char) => char.charCodeAt(0));
      heard.get(channel)?.(null, bytes ? { ...value, bytes } : value ?? undefined);
    },
  });
  (__POINT_PRELOAD__)(() => ({ contextBridge, ipcRenderer }));
};
