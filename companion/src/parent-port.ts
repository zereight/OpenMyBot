export interface ParentPort {
  on(event: "message", listener: (event: { data?: unknown }) => void): void;
  postMessage(message: unknown): void;
}

type Parent = Pick<NodeJS.Process, "on" | "once" | "send"> & { parentPort?: ParentPort };

/** The private port of the desktop app that started this sidecar: Electron's utility-process port, or, for a shell that
 * is not Electron, Node's child channel named by OMB_DESKTOP_CHANNEL=child. Such a shell going away ends the sidecar.
 * Undefined when a person started it. */
export function claimParentPort(self: Parent, env: NodeJS.ProcessEnv, shellGone: () => void): ParentPort | undefined {
  const named = env.OMB_DESKTOP_CHANNEL === "child";
  delete env.OMB_DESKTOP_CHANNEL;
  if (self.parentPort || !named || !self.send) return self.parentPort;
  self.once("disconnect", shellGone);
  return {
    on: (_event, listener) => { self.on("message", (data) => listener({ data })); },
    postMessage: (message) => { self.send?.(message); },
  };
}
