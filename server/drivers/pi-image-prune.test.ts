import { describe, expect, it } from "vitest";

import {
  DEFAULT_IMAGE_KEEP_TURNS,
  DEFAULT_IMAGE_PRUNE_STRIDE,
  PRUNED_IMAGE_PLACEHOLDER,
  parsePiImagePruneConfig,
  pruneOlderTurnImages,
  resolvePiImagePruneConfig,
} from "./pi-image-prune.ts";

type TestBlock =
  | { type: "text"; text: string }
  | { type: "image"; data: string; mimeType: string }
  | { type: "toolCall"; id: string; name: string };

interface TestMessage {
  role: string;
  content: string | TestBlock[];
}

function makeTurn(index: number, includeToolImage = false): TestMessage[] {
  const messages: TestMessage[] = [
    {
      role: "user",
      content: [
        { type: "text", text: `turn ${index} prompt` },
        { type: "image", data: `base64-user-${index}`, mimeType: "image/png" },
      ],
    },
  ];
  if (includeToolImage) {
    messages.push({
      role: "toolResult",
      content: [
        { type: "text", text: `screenshot ${index}` },
        { type: "image", data: `base64-tool-${index}`, mimeType: "image/jpeg" },
      ],
    });
  }
  messages.push({
    role: "assistant",
    content: [{ type: "text", text: `turn ${index} reply` }],
  });
  return messages;
}

describe("pi older-turn image pruning", () => {
  it("resolves and parses config with defaults, overrides, and opt-out", () => {
    expect(resolvePiImagePruneConfig({})).toEqual({
      keepRecentTurns: DEFAULT_IMAGE_KEEP_TURNS,
      stride: DEFAULT_IMAGE_PRUNE_STRIDE,
    });
    expect(resolvePiImagePruneConfig({ OMB_PI_IMAGE_KEEP_TURNS: "3", OMB_PI_IMAGE_PRUNE_STRIDE: "1" })).toEqual({
      keepRecentTurns: 3,
      stride: 1,
    });
    expect(resolvePiImagePruneConfig({ OMB_PI_IMAGE_KEEP_TURNS: "off" })).toBeNull();
    expect(resolvePiImagePruneConfig({ OMB_PI_IMAGE_KEEP_TURNS: "FALSE" })).toBeNull();
    expect(resolvePiImagePruneConfig({ OMB_PI_IMAGE_KEEP_TURNS: "disabled" })).toBeNull();
    expect(resolvePiImagePruneConfig({ OMB_PI_IMAGE_KEEP_TURNS: "-1", OMB_PI_IMAGE_PRUNE_STRIDE: "0" })).toEqual({
      keepRecentTurns: DEFAULT_IMAGE_KEEP_TURNS,
      stride: DEFAULT_IMAGE_PRUNE_STRIDE,
    });
    expect(parsePiImagePruneConfig(null)).toBeNull();
    expect(parsePiImagePruneConfig(false)).toBeNull();
    expect(parsePiImagePruneConfig({ keepRecentTurns: 1, stride: 2 })).toEqual({ keepRecentTurns: 1, stride: 2 });
  });

  it("keeps images in recent N turns and replaces older turns while preserving non-image content and system messages", () => {
    const system: TestMessage = { role: "system", content: "You are a helpful assistant." };
    const messages: TestMessage[] = [
      system,
      ...makeTurn(0, true),
      ...makeTurn(1, false),
      ...makeTurn(2, true),
      ...makeTurn(3, false),
    ];

    const pruned = pruneOlderTurnImages(messages, { keepRecentTurns: 2, stride: 1 });
    expect(pruned[0]).toBe(system);
    expect(pruned[1]).toEqual({
      role: "user",
      content: [
        { type: "text", text: "turn 0 prompt" },
        { type: "text", text: PRUNED_IMAGE_PLACEHOLDER },
      ],
    });
    expect(pruned[2]).toEqual({
      role: "toolResult",
      content: [
        { type: "text", text: "screenshot 0" },
        { type: "text", text: PRUNED_IMAGE_PLACEHOLDER },
      ],
    });
    expect(pruned[3]).toBe(messages[3]);
    expect(pruned[4]).toEqual({
      role: "user",
      content: [
        { type: "text", text: "turn 1 prompt" },
        { type: "text", text: PRUNED_IMAGE_PLACEHOLDER },
      ],
    });
    expect(pruned[6]).toBe(messages[6]);
    expect(pruned[7]).toBe(messages[7]);
    expect(pruned[9]).toBe(messages[9]);

    expect((messages[1]!.content as TestBlock[])[1]).toEqual({
      type: "image",
      data: "base64-user-0",
      mimeType: "image/png",
    });
  });

  it("uses stepped cutoff stride to keep the pruned prefix byte-identical across turns", () => {
    const system: TestMessage = { role: "system", content: "system" };
    const cfg = { keepRecentTurns: 2, stride: 4 };

    const fiveTurns = [system, ...makeTurn(0), ...makeTurn(1), ...makeTurn(2), ...makeTurn(3), ...makeTurn(4)];
    expect(pruneOlderTurnImages(fiveTurns, cfg)).toBe(fiveTurns);

    const sixTurns = [...fiveTurns, ...makeTurn(5)];
    const pruned6 = pruneOlderTurnImages(sixTurns, cfg);
    expect(pruned6).not.toBe(sixTurns);
    for (const idx of [1, 3, 5, 7]) {
      expect((pruned6[idx]!.content as TestBlock[])[1]).toEqual({ type: "text", text: PRUNED_IMAGE_PLACEHOLDER });
    }
    expect((pruned6[9]!.content as TestBlock[])[1]).toMatchObject({ type: "image", data: "base64-user-4" });
    expect((pruned6[11]!.content as TestBlock[])[1]).toMatchObject({ type: "image", data: "base64-user-5" });

    const eightTurns = [...sixTurns, ...makeTurn(6), ...makeTurn(7)];
    const pruned8 = pruneOlderTurnImages(eightTurns, cfg);
    expect(pruned8.slice(0, 9)).toEqual(pruned6.slice(0, 9));
    expect((pruned8[9]!.content as TestBlock[])[1]).toMatchObject({ type: "image", data: "base64-user-4" });

    const tenTurns = [...eightTurns, ...makeTurn(8), ...makeTurn(9)];
    const pruned10 = pruneOlderTurnImages(tenTurns, cfg);
    expect((pruned10[9]!.content as TestBlock[])[1]).toEqual({ type: "text", text: PRUNED_IMAGE_PLACEHOLDER });
    expect((pruned10[15]!.content as TestBlock[])[1]).toEqual({ type: "text", text: PRUNED_IMAGE_PLACEHOLDER });
    expect((pruned10[17]!.content as TestBlock[])[1]).toMatchObject({ type: "image", data: "base64-user-8" });
    expect((pruned10[19]!.content as TestBlock[])[1]).toMatchObject({ type: "image", data: "base64-user-9" });
  });

  it("deduplicates consecutive images into one placeholder and handles non-standard roles", () => {
    const messages: TestMessage[] = [
      { role: "system", content: "sys" },
      { role: "compactionSummary", content: "earlier summary" },
      {
        role: "user",
        content: [
          { type: "image", data: "img-a", mimeType: "image/png" },
          { type: "image", data: "img-b", mimeType: "image/png" },
          { type: "text", text: "compare these" },
          { type: "image", data: "img-c", mimeType: "image/png" },
        ],
      },
      { role: "assistant", content: [{ type: "text", text: "done" }] },
      { role: "user", content: [{ type: "text", text: "next" }] },
    ];

    const pruned = pruneOlderTurnImages(messages, { keepRecentTurns: 1, stride: 1 });
    expect(pruned[1]).toBe(messages[1]);
    expect(pruned[2]).toEqual({
      role: "user",
      content: [
        { type: "text", text: PRUNED_IMAGE_PLACEHOLDER },
        { type: "text", text: "compare these" },
        { type: "text", text: PRUNED_IMAGE_PLACEHOLDER },
      ],
    });
    expect(pruneOlderTurnImages(pruned, { keepRecentTurns: 1, stride: 1 })).toBe(pruned);
  });
});
