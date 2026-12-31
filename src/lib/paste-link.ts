export function isWebLink(value: string): boolean {
  if (!/^https?:\/\/\S+$/i.test(value)) return false;
  try {
    const url = new URL(value);
    return (url.protocol === "http:" || url.protocol === "https:") && Boolean(url.hostname);
  } catch {
    return false;
  }
}

export function pastedWebLink(pasted: string): string | null {
  const trimmed = pasted.trim();
  return isWebLink(trimmed) ? trimmed : null;
}

export function linkOverSelection(selection: string, pasted: string): string | null {
  const url = pastedWebLink(pasted);
  const label = selection.trim();
  if (!url || !label || /[\r\n]/.test(selection) || pastedWebLink(label)) return null;
  const lead = selection.slice(0, selection.indexOf(label));
  const trail = selection.slice(lead.length + label.length);
  return `${lead}[${label.replace(/[[\]\\]/g, "\\$&")}](${url.replace(/\(/g, "%28").replace(/\)/g, "%29")})${trail}`;
}

export function pasteLinkOverSelection(
  field: HTMLTextAreaElement,
  pasted: string,
  write: (value: string, caret: number) => void,
): boolean {
  const link = linkOverSelection(field.value.slice(field.selectionStart, field.selectionEnd), pasted);
  if (!link) return false;
  insertKeepingUndo(field, link, write);
  return true;
}

export function insertKeepingUndo(
  field: HTMLTextAreaElement,
  text: string,
  fallback: (value: string, caret: number) => void,
): void {
  const start = field.selectionStart;
  const end = field.selectionEnd;
  if (typeof document.execCommand === "function" && document.execCommand("insertText", false, text)) return;
  fallback(field.value.slice(0, start) + text + field.value.slice(end), start + text.length);
}
