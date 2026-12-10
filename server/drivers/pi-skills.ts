import { deniedNativeSkills } from "../native-skill-choices.ts";
import { engineUserSkills } from "../native-skills.ts";

/** Pi has no switch for one skill: a bot that switched one off gets `--no-skills` and each other skill Pi would load by
 * itself, by folder. */
export function piDisabledNativeSkillArgs(botId: string | undefined, env: Record<string, string | undefined>): string[] {
  if (!botId) return [];
  const denied = new Set(deniedNativeSkills(botId).names);
  const loaded = engineUserSkills({ driverKind: "piAgent", environment: { HOME: env.HOME } });
  if (!loaded.some((skill) => denied.has(skill.name))) return [];
  return ["--no-skills", ...loaded.filter((skill) => !denied.has(skill.name)).flatMap((skill) => ["--skill", skill.folder])];
}
