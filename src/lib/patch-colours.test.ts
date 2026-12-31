import { expect, it } from "vitest";
import { patchLanguage } from "./code-file";
import { grammarFile } from "./highlighter";
import { colourPatch, type PatchLine } from "./patch-colours";

const lines = (patch: string): PatchLine[] => patch.split("\n").map((line) => ({ kind: ({ "@": "hunk", "+": "added", "-": "removed" } as const)[line[0]!] ?? "same", text: line.slice(1) }));
const colourOf = (line: { text: string; colour?: string }[] | undefined, word: string) => line?.find((part) => part.text.includes(word))?.colour;

it("names a grammar the app has for the files a checkout holds", () => {
  const files = {
    "a/QaModules.kt": "kotlin", "build.gradle": "groovy", "build.gradle.kts": "kotlin", "QaPerfProvider.m": "objective-c", "A.mm": "objective-cpp", "Info.plist": "xml",
    "Target.xcconfig": "ini", "project.pbxproj": "c", "Podfile": "ruby", "Dockerfile.dev": "dockerfile", "ios/.env.local": "dotenv", "CMakeLists.txt": "cmake", "Cargo.lock": "toml", "README.md": "markdown",
    "icon.svg": "xml", "main.tf": "terraform", "App.vue": "vue", "x.ts": "typescript",
  };
  for (const [path, lang] of Object.entries(files)) {
    expect(patchLanguage(path), path).toBe(lang);
    expect(grammarFile(lang), path).toBeDefined();
  }
  expect(patchLanguage("LICENSE")).toBeUndefined();
  expect(patchLanguage("x.constructor")).toBeUndefined();
});

it("reads the removed and the added lines apart, and a comment on across lines", async () => {
  const patch = lines("@1\n val a = 1\n-/* gone\n+/* kept\n+still */\n+val b = 2\n@9\n val c = 3");
  const read = await colourPatch("A.kt", patch, () => true);
  expect(read!.map((line) => line?.map((part) => part.text).join(""))).toEqual([undefined, "val a = 1", "/* gone", "/* kept", "still */", "val b = 2", undefined, "val c = 3"]);
  expect(colourOf(read![4], "still")).toBe(colourOf(read![3], "kept"));
  expect(colourOf(read![5], "val")).toBe(colourOf(read![1], "val"));
  expect(colourOf(read![5], "val")).not.toBe(colourOf(read![4], "still"));
});

it("keeps a comment open over many lines", async () => {
  const read = await colourPatch("a.kt", lines(`@1\n+/*\n${"+ word\n".repeat(150)}+*/\n+val b = 2`), () => true);
  expect(colourOf(read![140], "word")).toBe(colourOf(read![2], "word"));
  expect(colourOf(read!.at(-1), "val")).not.toBe(colourOf(read![2], "word"));
});

it("leaves a file no grammar fits plain, and stops when it is closed", async () => {
  expect(await colourPatch("LICENSE", lines("@1\n+x"), () => true)).toBeNull();
  expect(await colourPatch("a.ts", lines("@1\n+x"), () => false)).toBeNull();
});
