import { describe, expect, it } from "vitest";

import { renderAvatarSvg } from "../packages/phone-protocol/src/open-bot-avatar/render.ts";
import { OBJECT_BODIES } from "./object-bodies.ts";

describe("avatar svg", () => {
  it("names the avatar with aria-label only, so no <title> tooltip hides the row's", () => {
    const svg = renderAvatarSvg(OBJECT_BODIES["obj-mug"]);
    expect(svg).toContain('role="img"');
    expect(svg).toContain('aria-label="Mug"');
    expect(svg).not.toContain("<title>");
  });

  it.each(Object.keys(OBJECT_BODIES))("draws %s without <use>, which WebKit keeps in memory after the avatar is gone: write the outline in place", (id) => {
    const svg = renderAvatarSvg(OBJECT_BODIES[id as keyof typeof OBJECT_BODIES]);
    expect(svg).toContain("<path d=");
    expect(svg).not.toContain("<use");
  });
});
