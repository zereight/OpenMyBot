import { EventEmitter } from "node:events";

import { describe, expect, it, vi } from "vitest";

import { claimParentPort } from "../src/parent-port.ts";

const child = () => Object.assign(new EventEmitter(), { send: vi.fn(() => true) });

describe("the sidecar's private port", () => {
  it("is a shell's child channel when the shell names it, once", () => {
    const self = child(), env: NodeJS.ProcessEnv = { OMB_DESKTOP_CHANNEL: "child" }, gone = vi.fn(), heard = vi.fn();
    const port = claimParentPort(self as never, env, gone);
    port?.on("message", heard);
    self.emit("message", { type: "a" });
    port?.postMessage({ type: "b" });
    expect(heard).toHaveBeenCalledExactlyOnceWith({ data: { type: "a" } });
    expect(self.send).toHaveBeenCalledExactlyOnceWith({ type: "b" });
    expect(env).toEqual({});
    self.emit("disconnect");
    expect(gone).toHaveBeenCalledOnce();
  });

  it("is never a channel nobody named", () => {
    expect(claimParentPort(child() as never, {}, vi.fn())).toBeUndefined();
  });

  it("is Electron's port in the desktop app", () => {
    const parentPort = { on: vi.fn(), postMessage: vi.fn() };
    expect(claimParentPort(Object.assign(child(), { parentPort }) as never, {}, vi.fn())).toBe(parentPort);
  });
});
