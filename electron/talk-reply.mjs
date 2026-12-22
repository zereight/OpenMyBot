export function replyPreview(text, limit = 400) {
  const plain = String(text ?? "")
    .slice(0, limit * 4)
    .replace(/```/g, " ")
    .replace(/^[ \t]*#{1,6}[ \t]+/gm, "")
    .replace(/^[ \t]*(?:[-*+]|\d+[.)])[ \t]+/gm, "")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/(\*\*|__)(?=\S)(.+?)(?<=\S)\1/g, "$2")
    .replace(/(^|[\s(])([*_])(?=\S)(.+?)(?<=\S)\2(?=$|[\s).,;:!?])/g, "$1$3")
    .replace(/`/g, "")
    .replace(/\s+/g, " ")
    .trim();
  if (plain.length <= limit) return plain;
  const room = plain.slice(0, limit - 1);
  const space = plain[limit - 1] === " " ? limit - 1 : room.lastIndexOf(" ");
  return `${(space > 0 ? plain.slice(0, space) : room).trimEnd()}…`;
}
