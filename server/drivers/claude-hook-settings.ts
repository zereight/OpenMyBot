function hookCommand(argv: readonly string[], platform: NodeJS.Platform): Record<string, unknown> {
  return platform === "win32"
    ? { type: "command", command: argv[0], args: argv.slice(1), timeout: 5 }
    : { type: "command", command: argv.map(path => `'${path.replace(/'/g, "'\\''")}'`).join(" "), timeout: 5 };
}

export function browserGuardHookSettings(helperPath: string, platform: NodeJS.Platform = process.platform): Record<string, unknown> {
  return { PreToolUse: [{ matcher: "Bash|PowerShell|Monitor", hooks: [hookCommand([process.execPath, helperPath], platform)] }] };
}

export function toolGuardHookSettings(helperPath: string, rulesPath: string, platform: NodeJS.Platform = process.platform): Record<string, unknown> {
  return { PreToolUse: [{ matcher: "", hooks: [hookCommand([helperPath, "tool-guard", "--rules", rulesPath], platform)] }] };
}

export function mergeHookSettings(...sources: Array<Record<string, unknown> | undefined>): Record<string, unknown> {
  const merged: Record<string, unknown[]> = {};
  for (const source of sources) {
    if (!source) continue;
    for (const [event, entries] of Object.entries(source)) {
      if (!Array.isArray(entries)) continue;
      merged[event] = [...(merged[event] ?? []), ...entries];
    }
  }
  return merged;
}
