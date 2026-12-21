// The desktop app's private port to this server, and the only place in the server that listens on it.
//
// Electron's utility-process port holds what the app posted until its first listener is attached, then delivers it
// once, to whoever listens at that moment. A receiver that attaches later never sees those messages: the app's owner
// capability, posted as the server starts, was lost that way whenever a module listening at import ran ahead of the
// server's own receiver. So one listener is attached here, as this module loads, and every receiver registers with it
// instead. Each receiver is handed every message in arrival order, including the ones that arrived before it
// registered, and none can consume or drop a message meant for another.
//
// A desktop shell that is not Electron starts the server with Node's own child channel (NODE_CHANNEL_FD) and
// OMB_DESKTOP_CHANNEL=child; that channel is then the port. Node holds what the shell wrote until the first listener.
// The variable is removed as it is read, so nothing this server starts takes its own parent for the desktop app.
//
// Plain Node (`openmausbot serve`, a Cloud home) has neither: `desktopParent` is undefined and nothing is kept.

export type ParentMessageEvent = { data?: unknown };
export type ParentMessageListener = (event: ParentMessageEvent) => void;
export interface ParentPortLike {
  on(event: "message", listener: ParentMessageListener): void;
  postMessage(message: object): void;
}
export interface DesktopParent extends ParentPortLike {
  /** Startup is over: receivers that register from now on hear only what arrives after them, and nothing is kept. */
  seal(): void;
}

/** A sealed backlog is the normal state; this only bounds a process that never says its startup is over. */
export const PARENT_BACKLOG_LIMIT = 1024;

type Receiver = { listener: ParentMessageListener; waiting: ParentMessageEvent[] | null };

export function createParentDispatcher(port: ParentPortLike, options: { defer?: (work: () => void) => void; limit?: number } = {}): DesktopParent {
  const defer = options.defer ?? ((work) => void setImmediate(work));
  const limit = options.limit ?? PARENT_BACKLOG_LIMIT;
  const receivers: Receiver[] = [];
  let backlog: ParentMessageEvent[] | null = [];

  const hand = (receiver: Receiver, event: ParentMessageEvent) => {
    try {
      receiver.listener(event);
    } catch (error) {
      console.error(`[desktop-sync] a private parent message receiver failed: ${error instanceof Error ? error.message : String(error)}`);
    }
  };

  port.on("message", (event) => {
    if (backlog && backlog.push(event) >= limit) backlog = null;
    // A snapshot: a receiver registered by another's handling starts with the backlog, which already holds this one.
    for (const receiver of receivers.slice()) {
      if (receiver.waiting) receiver.waiting.push(event);
      else hand(receiver, event);
    }
  });

  return {
    on(event, listener) {
      if (event !== "message") return;
      const receiver: Receiver = { listener, waiting: backlog ? [...backlog] : [] };
      receivers.push(receiver);
      // Never inside the registering call: a receiver registered part-way through a module would run before the
      // values declared after it exist. Earlier messages reach it once the registering code has run on, as the
      // port's own delivery does.
      defer(() => {
        const waiting = receiver.waiting ?? [];
        // Emptied in place, so a message that arrives while these are handled still follows them.
        while (waiting.length) hand(receiver, waiting.shift()!);
        receiver.waiting = null;
      });
    },
    postMessage(message) { port.postMessage(message); },
    seal() { backlog = null; },
  };
}

type ChildChannel = {
  send?: (message: object) => unknown;
  on(event: "message", listener: (data: unknown) => void): unknown;
  once(event: "disconnect", listener: () => void): unknown;
};

/** Node's child channel as the desktop port, claimed once by the server a shell started with OMB_DESKTOP_CHANNEL=child. */
export function claimChildChannel(
  child: ChildChannel,
  env: NodeJS.ProcessEnv,
  shellGone: () => void = () => { process.kill(process.pid, "SIGTERM"); },
): ParentPortLike | undefined {
  const named = env.OMB_DESKTOP_CHANNEL === "child";
  delete env.OMB_DESKTOP_CHANNEL;
  const send = child.send?.bind(child);
  if (!named || !send) return undefined;
  child.once("disconnect", shellGone);
  return {
    on(_event, listener) { child.on("message", (data) => listener({ data })); },
    postMessage(message) { send(message); },
  };
}

const port = (process as NodeJS.Process & { parentPort?: ParentPortLike }).parentPort ?? claimChildChannel(process, process.env);

/** Private to whoever started this server as the desktop app's: Electron's utility process, or a shell's child channel. */
export const desktopParent: DesktopParent | undefined = port ? createParentDispatcher(port) : undefined;
