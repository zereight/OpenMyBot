import { prepared } from "./message-db.ts";

export interface TypedSlashLine {
  text: string;
  at: number;
  senderId: string | null;
}

export function typedSlashLines(threadIds: readonly string[]): TypedSlashLine[] {
  const ids = [...new Set(threadIds.filter((id) => id.length > 0))];
  if (ids.length === 0) return [];
  return prepared(
    "SELECT m.text AS text, m.at AS at, json_extract(m.json, '$.sender.id') AS senderId FROM json_each(?) j " +
      "JOIN messages m ON m.thread_id = j.value WHERE m.role = 'user' AND m.kind = 'text' AND instr(m.text, '/') > 0 " +
      "AND json_extract(m.json, '$.sendId') IS NOT NULL AND COALESCE(json_extract(m.json, '$.steered'), " +
      "json_extract(m.json, '$.automated'), json_extract(m.json, '$.relayed'), json_extract(m.json, '$.aside'), " +
      "json_extract(m.json, '$.via'), json_extract(m.json, '$.peerAsk'), json_extract(m.json, '$.fromApp')) IS NULL",
  ).all(JSON.stringify(ids)) as unknown as TypedSlashLine[];
}
