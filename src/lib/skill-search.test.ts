import { describe, expect, it } from "vitest";
import { filterAndRankSkills, scoreSkillMatch, scoreSkillName } from "./skill-search";

describe("scoreSkillName", () => {
  it("ranks exact > prefix > word-boundary substring > boundary subsequence > mid-word substring > general subsequence", () => {
    const exact = scoreSkillName("rn", "rn")!;
    const prefix = scoreSkillName("rn-helper", "rn")!;
    const wordSub = scoreSkillName("app-rn-check", "rn")!;
    const boundaryFuzzy = scoreSkillName("release-notes", "rn")!;
    const midSub = scoreSkillName("learn", "rn")!;
    const generalFuzzy = scoreSkillName("standup", "stndp")!;

    expect(exact).toBeGreaterThan(prefix);
    expect(prefix).toBeGreaterThan(wordSub);
    expect(wordSub).toBeGreaterThan(boundaryFuzzy);
    expect(boundaryFuzzy).toBeGreaterThan(midSub);
    expect(midSub).toBeGreaterThan(generalFuzzy);
  });

  it("matches acronym and fuzzy queries across word separators", () => {
    expect(scoreSkillName("fix-layout-shift", "fls")).not.toBeNull();
    expect(scoreSkillName("fix-layout-shift", "fixsh")).not.toBeNull();
    expect(scoreSkillName("fix-layout-shift", "fxsh")).not.toBeNull();
    expect(scoreSkillName("mini-swe-agent", "msa")).not.toBeNull();
    expect(scoreSkillName("engine-model-check", "emc")).not.toBeNull();
    expect(scoreSkillName("standup", "stndp")).not.toBeNull();
  });

  it("picks the word-boundary alignment over an earlier non-boundary letter", () => {
    const boundaryHit = scoreSkillName("standup-note", "sn")!;
    const nonBoundaryHit = scoreSkillName("standup", "sn")!;
    expect(boundaryHit).toBeGreaterThan(nonBoundaryHit);
  });

  it("rejects two-character scattered non-boundary matches while allowing boundary starts and longer queries", () => {
    expect(scoreSkillName("context", "ot")).toBeNull();
    expect(scoreSkillName("context", "ct")).not.toBeNull();
    expect(scoreSkillName("standup", "ndp")).not.toBeNull();
    expect(scoreSkillName("standup", "release")).toBeNull();
  });

  it("prefers shorter names within the same tier", () => {
    expect(scoreSkillName("fork", "fo")!).toBeGreaterThan(scoreSkillName("fork-release", "fo")!);
  });
});

describe("filterAndRankSkills", () => {
  const skills = [
    { name: "learn", description: "Saves a reusable procedure." },
    { name: "fix-layout-shift", description: "화면 밀림과 레이아웃 시프트를 수정합니다.", source: "local-import" },
    { name: "release-notes", description: "Drafts release notes from merged pull requests.", source: "org/release" },
    { name: "standup", description: "Writes the weekly standup note.", source: "bundled" },
    { name: "btw", aliases: ["byb"], description: "Ask a side question." },
  ];

  const rank = (query: string) =>
    filterAndRankSkills(skills, query, (skill) => ({
      name: skill.name,
      aliases: skill.aliases,
      secondary: [skill.description, ...(skill.source ? [skill.source] : [])],
    })).map((skill) => skill.name);

  it("keeps original order when the query is blank", () => {
    expect(rank("   ")).toEqual(skills.map((s) => s.name));
  });

  it("ranks boundary-acronym skill matches above mid-word substring matches and avoids description subsequence noise", () => {
    expect(rank("rn")).toEqual(["release-notes", "learn"]);
    expect(rank("fls")).toEqual(["fix-layout-shift"]);
  });

  it("supports leading slash on names while keeping slash matching for secondary sources", () => {
    expect(rank("/fls")).toEqual(["fix-layout-shift"]);
    expect(rank("org/")).toEqual(["release-notes"]);
  });

  it("matches multi-token queries across name and description including Korean text", () => {
    expect(rank("fix shift")).toEqual(["fix-layout-shift"]);
    expect(rank("weekly note")).toEqual(["standup"]);
    expect(rank("레이아웃 수정")).toEqual(["fix-layout-shift"]);
    expect(rank("weekly missing")).toEqual([]);
  });

  it("gives exact alias matches top rank", () => {
    expect(rank("BYB")).toEqual(["btw"]);
    expect(scoreSkillMatch({ name: "btw", aliases: ["byb"] }, "byb")).toBe(60_000);
  });
});
