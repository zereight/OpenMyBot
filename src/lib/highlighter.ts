import type { HighlighterCore } from "shiki/core";

// Shiki's package entry registers every grammar and theme (hundreds of chunks), so each one is imported on its own.
export const SHIKI_THEMES = {
  themes: { light: "github-light-default", dark: "github-dark-default" },
  defaultColor: "light-dark()",
} as const;
const grammarLoaders = {
  javascript: () => import("shiki/langs/javascript.mjs"),
  jsx: () => import("shiki/langs/jsx.mjs"),
  typescript: () => import("shiki/langs/typescript.mjs"),
  tsx: () => import("shiki/langs/tsx.mjs"),
  json: () => import("shiki/langs/json.mjs"),
  jsonc: () => import("shiki/langs/jsonc.mjs"),
  json5: () => import("shiki/langs/json5.mjs"),
  bash: () => import("shiki/langs/bash.mjs"),
  powershell: () => import("shiki/langs/powershell.mjs"),
  fish: () => import("shiki/langs/fish.mjs"),
  python: () => import("shiki/langs/python.mjs"),
  html: () => import("shiki/langs/html.mjs"),
  css: () => import("shiki/langs/css.mjs"),
  scss: () => import("shiki/langs/scss.mjs"),
  sass: () => import("shiki/langs/sass.mjs"),
  less: () => import("shiki/langs/less.mjs"),
  markdown: () => import("shiki/langs/markdown.mjs"),
  mdx: () => import("shiki/langs/mdx.mjs"),
  yaml: () => import("shiki/langs/yaml.mjs"),
  toml: () => import("shiki/langs/toml.mjs"),
  xml: () => import("shiki/langs/xml.mjs"),
  c: () => import("shiki/langs/c.mjs"),
  cpp: () => import("shiki/langs/cpp.mjs"),
  csharp: () => import("shiki/langs/csharp.mjs"),
  rust: () => import("shiki/langs/rust.mjs"),
  go: () => import("shiki/langs/go.mjs"),
  ruby: () => import("shiki/langs/ruby.mjs"),
  php: () => import("shiki/langs/php.mjs"),
  java: () => import("shiki/langs/java.mjs"),
  kotlin: () => import("shiki/langs/kotlin.mjs"),
  swift: () => import("shiki/langs/swift.mjs"),
  dart: () => import("shiki/langs/dart.mjs"),
  r: () => import("shiki/langs/r.mjs"),
  lua: () => import("shiki/langs/lua.mjs"),
  sql: () => import("shiki/langs/sql.mjs"),
  graphql: () => import("shiki/langs/graphql.mjs"),
  proto: () => import("shiki/langs/proto.mjs"),
  dockerfile: () => import("shiki/langs/dockerfile.mjs"),
  makefile: () => import("shiki/langs/makefile.mjs"),
  diff: () => import("shiki/langs/diff.mjs"),
  wasm: () => import("shiki/langs/wasm.mjs"),
  groovy: () => import("shiki/langs/groovy.mjs"),
  "objective-c": () => import("shiki/langs/objective-c.mjs"),
  "objective-cpp": () => import("shiki/langs/objective-cpp.mjs"),
  ini: () => import("shiki/langs/ini.mjs"),
  properties: () => import("shiki/langs/properties.mjs"),
  dotenv: () => import("shiki/langs/dotenv.mjs"),
  vue: () => import("shiki/langs/vue.mjs"),
  svelte: () => import("shiki/langs/svelte.mjs"),
  astro: () => import("shiki/langs/astro.mjs"),
  hcl: () => import("shiki/langs/hcl.mjs"),
  terraform: () => import("shiki/langs/terraform.mjs"),
  nginx: () => import("shiki/langs/nginx.mjs"),
  apache: () => import("shiki/langs/apache.mjs"),
  perl: () => import("shiki/langs/perl.mjs"),
  scala: () => import("shiki/langs/scala.mjs"),
  elixir: () => import("shiki/langs/elixir.mjs"),
  erlang: () => import("shiki/langs/erlang.mjs"),
  haskell: () => import("shiki/langs/haskell.mjs"),
  clojure: () => import("shiki/langs/clojure.mjs"),
  zig: () => import("shiki/langs/zig.mjs"),
  nix: () => import("shiki/langs/nix.mjs"),
  prisma: () => import("shiki/langs/prisma.mjs"),
  cmake: () => import("shiki/langs/cmake.mjs"),
  asm: () => import("shiki/langs/asm.mjs"),
  latex: () => import("shiki/langs/latex.mjs"),
  viml: () => import("shiki/langs/viml.mjs"),
  solidity: () => import("shiki/langs/solidity.mjs"),
  handlebars: () => import("shiki/langs/handlebars.mjs"),
  pug: () => import("shiki/langs/pug.mjs"),
  haml: () => import("shiki/langs/haml.mjs"),
  liquid: () => import("shiki/langs/liquid.mjs"),
  stylus: () => import("shiki/langs/stylus.mjs"),
  julia: () => import("shiki/langs/julia.mjs"),
  ocaml: () => import("shiki/langs/ocaml.mjs"),
  fsharp: () => import("shiki/langs/fsharp.mjs"),
  vb: () => import("shiki/langs/vb.mjs"),
  bat: () => import("shiki/langs/bat.mjs"),
  razor: () => import("shiki/langs/razor.mjs"),
  jinja: () => import("shiki/langs/jinja.mjs"),
  twig: () => import("shiki/langs/twig.mjs"),
  erb: () => import("shiki/langs/erb.mjs"),
  csv: () => import("shiki/langs/csv.mjs"),
  glsl: () => import("shiki/langs/glsl.mjs"),
  wgsl: () => import("shiki/langs/wgsl.mjs"),
  hlsl: () => import("shiki/langs/hlsl.mjs"),
  bicep: () => import("shiki/langs/bicep.mjs"),
  elm: () => import("shiki/langs/elm.mjs"),
  gleam: () => import("shiki/langs/gleam.mjs"),
  mermaid: () => import("shiki/langs/mermaid.mjs"),
  gherkin: () => import("shiki/langs/gherkin.mjs"),
  awk: () => import("shiki/langs/awk.mjs"),
  coffee: () => import("shiki/langs/coffee.mjs"),
  just: () => import("shiki/langs/just.mjs"),
  nushell: () => import("shiki/langs/nushell.mjs"),
  verilog: () => import("shiki/langs/verilog.mjs"),
  "system-verilog": () => import("shiki/langs/system-verilog.mjs"),
  vhdl: () => import("shiki/langs/vhdl.mjs"),
  tcl: () => import("shiki/langs/tcl.mjs"),
  crystal: () => import("shiki/langs/crystal.mjs"),
  scheme: () => import("shiki/langs/scheme.mjs"),
  lisp: () => import("shiki/langs/lisp.mjs"),
  pascal: () => import("shiki/langs/pascal.mjs"),
};
export type GrammarFile = keyof typeof grammarLoaders;
const grammarAlias: Record<string, GrammarFile> = {
  js: "javascript", node: "javascript",
  ts: "typescript",
  sh: "bash", zsh: "bash", shell: "bash",
  ps1: "powershell",
  py: "python",
  htm: "html",
  yml: "yaml",
  md: "markdown",
  svg: "xml",
  "c++": "cpp", cc: "cpp", cxx: "cpp",
  cs: "csharp", "c#": "csharp",
  rs: "rust",
  golang: "go",
  rb: "ruby",
  kt: "kotlin",
  gql: "graphql",
  protobuf: "proto",
  docker: "dockerfile",
  make: "makefile",
  gradle: "groovy",
  objc: "objective-c", objectivec: "objective-c", "obj-c": "objective-c",
  "objc++": "objective-cpp", "objective-c++": "objective-cpp",
  env: "dotenv",
  tf: "terraform",
  pl: "perl",
  ex: "elixir", exs: "elixir",
  erl: "erlang",
  hs: "haskell",
  clj: "clojure",
  tex: "latex",
  vim: "viml",
  sol: "solidity",
  hbs: "handlebars",
  jl: "julia",
  "f#": "fsharp",
  batch: "bat", cmd: "bat",
  nu: "nushell",
};
let highlighterPromise: Promise<HighlighterCore> | undefined;
const grammarLoading = new Map<string, Promise<void>>();

export function grammarFile(lang: string): GrammarFile | undefined {
  const alias = grammarAlias[lang];
  if (alias) return alias;
  return Object.prototype.hasOwnProperty.call(grammarLoaders, lang) ? lang as GrammarFile : undefined;
}

export function getHighlighter(): Promise<HighlighterCore> {
  if (highlighterPromise) return highlighterPromise;
  const created = (async () => {
    const { createHighlighterCore } = await import("shiki/core");
    const { createOnigurumaEngine } = await import("shiki/engine/oniguruma");
    const [light, dark, engine] = await Promise.all([
      import("shiki/themes/github-light-default.mjs"),
      import("shiki/themes/github-dark-default.mjs"),
      createOnigurumaEngine(import("shiki/wasm")),
    ]);
    return createHighlighterCore({ themes: [light.default, dark.default], langs: [], engine });
  })().catch((error: unknown) => {
    highlighterPromise = undefined;
    throw error;
  });
  highlighterPromise = created;
  return created;
}

export function loadGrammar(highlighter: HighlighterCore, file: GrammarFile): Promise<void> {
  const pending = grammarLoading.get(file);
  if (pending) return pending;
  const next = grammarLoaders[file]().then((mod) => highlighter.loadLanguage(mod.default)).catch((error: unknown) => {
    grammarLoading.delete(file);
    throw error;
  });
  grammarLoading.set(file, next);
  return next;
}
