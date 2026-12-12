export const CHECKPOINTS_ENV = "OMB_CHECKPOINTS";

const ENV_ON = new Set(["1", "true", "on", "yes"]);
const ENV_OFF = new Set(["0", "false", "off", "no"]);

export function checkpointsEnvOverride(env: NodeJS.ProcessEnv = process.env): boolean | undefined {
  const raw = env[CHECKPOINTS_ENV]?.trim().toLowerCase();
  if (raw && ENV_ON.has(raw)) return true;
  if (raw && ENV_OFF.has(raw)) return false;
  return undefined;
}

/** On unless OMB_CHECKPOINTS is off ("0", "false", "off", "no") or config.json has `features.checkpoints: false`; env wins. */
export function checkpointsEnabled(cfg: { features?: { checkpoints?: boolean } }, env: NodeJS.ProcessEnv = process.env): boolean {
  const pinned = checkpointsEnvOverride(env);
  return pinned ?? (cfg.features?.checkpoints !== false);
}

export function checkpointsEnvRefusal(wanted: boolean | undefined, env: NodeJS.ProcessEnv = process.env): string | null {
  if (wanted === undefined) return null;
  const pinned = checkpointsEnvOverride(env);
  if (pinned === undefined || pinned === wanted) return null;
  return `${CHECKPOINTS_ENV} is set where this server starts and forces workspace checkpoints ${pinned ? "on" : "off"}, so this change would not take effect. Change or unset ${CHECKPOINTS_ENV} there to manage this setting here.`;
}
