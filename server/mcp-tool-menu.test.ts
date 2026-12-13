import { describe, expect, it } from "vitest";

import { LISTED_CHARS_MAX } from "./mcp-directory.ts";
import { menuChars, planToolMenu, type MenuServer } from "./mcp-tool-menu.ts";

const server = (name: string, tools: number, chars = 100, core?: number): MenuServer => ({ name, tools: Array.from({ length: tools }, () => chars), ...(core === undefined ? {} : { core }) });

describe("the context-share trigger", () => {
  it("allows three hundredths of the window in characters, held to the listed-characters cap", () => {
    expect(menuChars(8_000)).toBe(960);
    expect(menuChars(128_000)).toBe(15_360);
    expect(menuChars(400_000)).toBe(48_000);
    expect(menuChars(10_000_000)).toBe(LISTED_CHARS_MAX);
    expect(menuChars(undefined)).toBe(menuChars(128_000));
    expect(menuChars(Number.NaN)).toBe(menuChars(128_000));
  });

  it("lists everything while the tools fit the count and the share", () => {
    const servers = [server("agents", 40, 300, 0), server("notes", 5, 300), server("crm", 10, 300)];
    expect(planToolMenu(servers, { limit: 127, contextWindow: 400_000 })).toEqual({ listed: [40, 5, 10], searched: false });
    expect(planToolMenu(servers, { limit: null, contextWindow: 8_000 })).toEqual({ listed: [40, 0, 0], searched: true });
  });

  it("takes the must-have core out of the share before the other servers fit in what is left", () => {
    const servers = [server("agents", 10, 1_000, 0), server("crm", 10, 1_000)];
    expect(planToolMenu(servers, { limit: null, contextWindow: 400_000 })).toEqual({ listed: [10, 10], searched: false });
    expect(planToolMenu(servers, { limit: null, contextWindow: 128_000 })).toEqual({ listed: [10, 0], searched: true });
  });

  it("leaves the other servers a third of the share, so a big agents server alone never sends them all to search", () => {
    expect(planToolMenu([server("agents", 70, 1_100, 0), server("notes", 5, 1_000)], { limit: null, contextWindow: 128_000 })).toEqual({ listed: [70, 5], searched: false });
    expect(planToolMenu([server("agents", 70, 1_100, 0), server("notes", 6, 1_000)], { limit: null, contextWindow: 128_000 })).toEqual({ listed: [70, 0], searched: true });
  });

  it("lists a core server above the must-have ranks as far as the share allows, ahead of the servers the bot used", () => {
    const servers = [server("agents", 3, 100, 0), server("browser", 20, 1_000, 2), server("crm", 15, 1_000)];
    expect(planToolMenu(servers, { limit: null, contextWindow: 400_000 }).listed).toEqual([3, 20, 15]);
    expect(planToolMenu(servers, { limit: null, contextWindow: 256_000, rank: ["crm"] }).listed).toEqual([3, 20, 0]);
    expect(planToolMenu(servers, { limit: null, contextWindow: 128_000 }).listed).toEqual([3, 15, 0]);
  });

  it("turns the search on for context share alone, on a provider with no count limit", () => {
    const servers = [server("agents", 10, 100, 0), server("big", 30, 2_000), server("small", 3, 500)];
    const menu = planToolMenu(servers, { limit: null, contextWindow: 128_000 });
    expect(menu).toEqual({ listed: [10, 0, 3], searched: true });
  });
});

describe("the tool menu past a limit", () => {
  it("keeps room for the search's three tools and lists the smallest servers whole", () => {
    expect(planToolMenu([server("a", 12), server("b", 5)], { limit: 13 }).listed).toEqual([0, 5]);
    expect(planToolMenu([server("a", 4), server("b", 40), server("c", 6)], { limit: 13 }).listed).toEqual([4, 0, 6]);
  });

  it("lists a core server in part when the count runs out, and the search holds the rest", () => {
    const menu = planToolMenu([server("computer", 100, 100, 1), server("agents", 51, 100, 0), server("notes", 5)], { limit: 127 });
    expect(menu).toEqual({ listed: [73, 51, 0], searched: true });
  });

  it("puts the servers the bot used first, most used first, before smaller unused ones", () => {
    const servers = [server("small", 2), server("crm", 30), server("mail", 20)];
    expect(planToolMenu(servers, { limit: 40 }).listed).toEqual([2, 0, 20]);
    expect(planToolMenu(servers, { limit: 40, rank: ["crm"] }).listed).toEqual([2, 30, 0]);
    expect(planToolMenu(servers, { limit: 40, rank: ["mail", "crm"] }).listed).toEqual([2, 0, 20]);
  });

  it("honors a tighter maxChars cap and pins previously listed servers ahead of changing rank for prefix-cache stability", () => {
    const servers = [server("agents", 10, 200, 0), server("browser", 15, 1_500), server("email", 5, 1_000)];
    expect(planToolMenu(servers, { limit: 120, contextWindow: 400_000 })).toEqual({ listed: [10, 15, 5], searched: false });
    expect(planToolMenu(servers, { limit: 120, contextWindow: 400_000, maxChars: 24_000 })).toEqual({ listed: [10, 0, 5], searched: true });
    const competing = [server("crm", 30), server("mail", 20)];
    expect(planToolMenu(competing, { limit: 40, rank: ["crm", "mail"], pinned: ["mail"] }).listed).toEqual([0, 20]);
  });
});
