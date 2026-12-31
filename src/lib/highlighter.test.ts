import { expect, it, vi } from "vitest";

const engine = vi.hoisted(() => Promise.withResolvers<never>());
vi.mock("shiki/themes/github-light-default.mjs", () => {
  throw new Error("theme failed to load");
});
vi.mock("shiki/themes/github-dark-default.mjs", () => ({ default: {} }));
vi.mock("shiki/wasm", () => ({ default: {} }));
vi.mock("shiki/engine/oniguruma", () => ({
  createOnigurumaEngine: async (wasm: Promise<unknown>) => {
    await wasm;
    return engine.promise;
  },
}));

it("reports a theme that fails to load only to its caller, even while the engine is still loading", async () => {
  const unhandled: unknown[] = [];
  const record = (reason: unknown) => { unhandled.push(reason); };
  const others = process.listeners("unhandledRejection");
  process.removeAllListeners("unhandledRejection");
  process.on("unhandledRejection", record);
  try {
    const { getHighlighter } = await import("./highlighter");
    const outcome = getHighlighter().then(() => "loaded", () => "failed");
    await new Promise((resolve) => setTimeout(resolve, 50));
    engine.reject(new Error("engine failed to load"));
    expect(await outcome).toBe("failed");
    expect(unhandled).toEqual([]);
  } finally {
    process.off("unhandledRejection", record);
    for (const listener of others) process.on("unhandledRejection", listener);
  }
});
