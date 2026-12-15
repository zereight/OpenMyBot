export const DEFAULT_IMAGE_KEEP_TURNS = 2;
export const DEFAULT_IMAGE_PRUNE_STRIDE = 4;
export const PRUNED_IMAGE_PLACEHOLDER = "(earlier image omitted to save tokens; re-read if needed)";

export interface PiImagePruneConfig {
  keepRecentTurns: number;
  stride: number;
}

function parseNonNegativeInt(raw: string | undefined): number | undefined {
  if (raw === undefined) return undefined;
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return undefined;
  const parsed = Number.parseInt(trimmed, 10);
  return Number.isSafeInteger(parsed) ? parsed : undefined;
}

export function resolvePiImagePruneConfig(env: Record<string, string | undefined>): PiImagePruneConfig | null {
  const rawKeep = env.OMB_PI_IMAGE_KEEP_TURNS?.trim().toLowerCase();
  if (rawKeep === "off" || rawKeep === "false" || rawKeep === "disabled") return null;
  const keepRecentTurns = parseNonNegativeInt(rawKeep) ?? DEFAULT_IMAGE_KEEP_TURNS;
  const parsedStride = parseNonNegativeInt(env.OMB_PI_IMAGE_PRUNE_STRIDE);
  const stride = parsedStride !== undefined && parsedStride >= 1 ? parsedStride : DEFAULT_IMAGE_PRUNE_STRIDE;
  return { keepRecentTurns, stride };
}

export function parsePiImagePruneConfig(raw: unknown): PiImagePruneConfig | null | undefined {
  if (raw === undefined) return undefined;
  if (raw === null || raw === false) return null;
  if (typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const obj = raw as Record<string, unknown>;
  const keepRecentTurns = typeof obj.keepRecentTurns === "number" && Number.isInteger(obj.keepRecentTurns) && obj.keepRecentTurns >= 0
    ? obj.keepRecentTurns
    : DEFAULT_IMAGE_KEEP_TURNS;
  const stride = typeof obj.stride === "number" && Number.isInteger(obj.stride) && obj.stride >= 1
    ? obj.stride
    : DEFAULT_IMAGE_PRUNE_STRIDE;
  return { keepRecentTurns, stride };
}

function isImageBlock(block: unknown): boolean {
  return Boolean(block && typeof block === "object" && (block as { type?: unknown }).type === "image");
}

function isPlaceholderBlock(block: unknown): boolean {
  return Boolean(
    block
    && typeof block === "object"
    && (block as { type?: unknown }).type === "text"
    && (block as { text?: unknown }).text === PRUNED_IMAGE_PLACEHOLDER,
  );
}

function pruneMessageImages(message: unknown): unknown {
  if (!message || typeof message !== "object") return message;
  const record = message as Record<string, unknown>;
  if (record.role === "system") return message;
  const content = record.content;
  if (!Array.isArray(content) || !content.some(isImageBlock)) return message;
  const nextContent: unknown[] = [];
  for (const block of content) {
    if (isImageBlock(block)) {
      if (!isPlaceholderBlock(nextContent[nextContent.length - 1])) {
        nextContent.push({ type: "text", text: PRUNED_IMAGE_PLACEHOLDER });
      }
      continue;
    }
    if (isPlaceholderBlock(block) && isPlaceholderBlock(nextContent[nextContent.length - 1])) {
      continue;
    }
    nextContent.push(block);
  }
  return { ...record, content: nextContent };
}

export function pruneOlderTurnImages<T>(messages: readonly T[], config: PiImagePruneConfig): readonly T[] {
  if (!messages.length) return messages;
  const keepRecentTurns = Math.max(0, Math.floor(config.keepRecentTurns));
  const stride = Math.max(1, Math.floor(config.stride));

  const messageTurns: number[] = Array.from({ length: messages.length });
  let currentTurn = 0;
  let hasMessageInCurrentTurn = false;
  for (let i = 0; i < messages.length; i += 1) {
    const msg = messages[i];
    const role = msg && typeof msg === "object" ? (msg as { role?: unknown }).role : undefined;
    if (role === "system") {
      messageTurns[i] = -1;
      continue;
    }
    messageTurns[i] = currentTurn;
    hasMessageInCurrentTurn = true;
    if (role === "assistant") {
      currentTurn += 1;
      hasMessageInCurrentTurn = false;
    }
  }
  const totalTurns = currentTurn + (hasMessageInCurrentTurn ? 1 : 0);
  const eligibleTurns = Math.max(0, totalTurns - keepRecentTurns);
  const cutoffTurn = Math.floor(eligibleTurns / stride) * stride;
  if (cutoffTurn <= 0) return messages;

  let changed = false;
  const next = messages.map((msg, index) => {
    const turn = messageTurns[index]!;
    if (turn < 0 || turn >= cutoffTurn) return msg;
    const pruned = pruneMessageImages(msg) as T;
    if (pruned !== msg) changed = true;
    return pruned;
  });
  return changed ? next : messages;
}
