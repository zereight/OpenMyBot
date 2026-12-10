import { join } from "node:path";

import { nativeSkillFolders } from "../imported-skills.ts";
import { deniedNativeSkills } from "../native-skill-choices.ts";
import { skillsInFolders } from "../native-skills.ts";
import { piAgentDir } from "./pi-agent-dir.ts";

/** Pi has no switch for one skill: a bot that switched one off gets `--no-skills` and each other skill Pi would find by
 * itself, by folder, in its order: the agent folder's skills, then ~/.agents/skills. */
export function piDisabledNativeSkillArgs(botId: string | undefined, env: Record<string, string | undefined>): string[] {
  if (!botId) return [];
  const denied = new Set(deniedNativeSkills(botId).names);
  const listed = nativeSkillFolders({ driverKind: "piAgent", environment: { HOME: env.HOME } }, { claudeUserSkills: false });
  const loaded = skillsInFolders([join(piAgentDir(env), "skills"), ...listed]);
  if (!loaded.some((skill) => denied.has(skill.name))) return [];
  return ["--no-skills", ...loaded.filter((skill) => !denied.has(skill.name)).flatMap((skill) => ["--skill", skill.folder])];
}
