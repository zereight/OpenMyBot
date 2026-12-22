type Json = Record<string, unknown>;
const RUN = /(.)\1{63,}/gsu;

export function pack(value: unknown): unknown {
  if (typeof value === "string") {
    const runs: unknown[] = [];
    let last = 0;
    for (const run of value.matchAll(RUN)) {
      runs.push(value.slice(last, run.index), [run[1], run[0].length / run[1].length]);
      last = run.index + run[0].length;
    }
    return runs.length ? { $runs: [...runs, value.slice(last)] } : value;
  }
  if (Array.isArray(value)) return value.map(pack);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries(Object.entries(value).map(([key, child]) => [key, pack(child)]));
}

export function unpack(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(unpack);
  if (!value || typeof value !== "object") return value;
  const record = value as Json;
  if (Array.isArray(record.$runs)) return record.$runs.map((run) => typeof run === "string" ? run : (run[0] as string).repeat(run[1] as number)).join("");
  return Object.fromEntries(Object.entries(record).map(([key, child]) => [key, unpack(child)]));
}

export function layout(value: unknown, depth: number, indent = " "): string {
  if (depth === 0 || !value || typeof value !== "object") return JSON.stringify(value);
  const inner = Array.isArray(value)
    ? value.map((child) => layout(child, depth - 1, `${indent} `))
    : Object.entries(value).map(([key, child]) => `${JSON.stringify(key)}: ${layout(child, depth - 1, `${indent} `)}`);
  const [open, close] = Array.isArray(value) ? "[]" : "{}";
  return inner.length ? `${open}\n${inner.map((line) => `${indent}${line}`).join(",\n")}\n${indent.slice(1)}${close}` : `${open}${close}`;
}
