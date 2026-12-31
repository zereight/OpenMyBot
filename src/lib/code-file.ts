const LANGUAGE_BY_EXTENSION: Record<string, string> = {
  ts: "typescript", mts: "typescript", cts: "typescript", tsx: "tsx",
  js: "javascript", mjs: "javascript", cjs: "javascript", jsx: "jsx",
  json: "json", jsonc: "jsonc", json5: "json5",
  py: "python", rb: "ruby", go: "go", rs: "rust", java: "java", kt: "kotlin", kts: "kotlin", swift: "swift", dart: "dart",
  c: "c", h: "c", cc: "cpp", cpp: "cpp", cxx: "cpp", hpp: "cpp", cs: "csharp", php: "php", lua: "lua", r: "r",
  sh: "bash", bash: "bash", zsh: "bash", fish: "fish", ps1: "powershell",
  css: "css", scss: "scss", sass: "sass", less: "less",
  yaml: "yaml", yml: "yaml", toml: "toml", xml: "xml",
  sql: "sql", graphql: "graphql", gql: "graphql", proto: "proto",
};

const extension = (name: string) => /\.([a-z0-9]+)$/i.exec(name)?.[1]?.toLowerCase() ?? "";

export function isCodeFile(name: string): boolean {
  return Object.hasOwn(LANGUAGE_BY_EXTENSION, extension(name));
}

export function codeFileLanguage(name: string): string {
  return isCodeFile(name) ? LANGUAGE_BY_EXTENSION[extension(name)]! : "text";
}

const PATCH_ONLY_EXTENSIONS: Record<string, string> = {
  html: "html", htm: "html", md: "markdown", markdown: "markdown", mdx: "mdx", patch: "diff", diff: "diff", csv: "csv",
  svg: "xml", plist: "xml", entitlements: "xml", storyboard: "xml", xib: "xml", xcscheme: "xml", xcworkspacedata: "xml", xcprivacy: "xml", xsd: "xml", xsl: "xml", csproj: "xml", props: "xml",
  gradle: "groovy", groovy: "groovy", m: "objective-c", mm: "objective-cpp", hh: "cpp", hxx: "cpp", ino: "cpp", modulemap: "c", pbxproj: "c", strings: "c", swiftinterface: "swift",
  xcconfig: "ini", ini: "ini", cfg: "ini", properties: "properties", env: "dotenv", webmanifest: "json", map: "json", resolved: "json", geojson: "json",
  podspec: "ruby", gemspec: "ruby", rake: "ruby", ru: "ruby", pyi: "python", bzl: "python", ksh: "bash", psm1: "powershell", bat: "bat", cmd: "bat", nu: "nushell",
  vue: "vue", svelte: "svelte", astro: "astro", styl: "stylus", hbs: "handlebars", handlebars: "handlebars", pug: "pug", haml: "haml", liquid: "liquid", erb: "erb", twig: "twig", j2: "jinja", jinja: "jinja", cshtml: "razor", razor: "razor", coffee: "coffee",
  tf: "terraform", tfvars: "terraform", hcl: "hcl", bicep: "bicep", nix: "nix", prisma: "prisma", cmake: "cmake", mk: "makefile", just: "just",
  pl: "perl", pm: "perl", scala: "scala", sbt: "scala", ex: "elixir", exs: "elixir", erl: "erlang", hrl: "erlang", hs: "haskell", clj: "clojure", cljs: "clojure", cljc: "clojure", edn: "clojure", zig: "zig", jl: "julia", ml: "ocaml", mli: "ocaml", fs: "fsharp", fsx: "fsharp", vb: "vb", elm: "elm", gleam: "gleam", cr: "crystal", scm: "scheme", lisp: "lisp", el: "lisp", pas: "pascal", tcl: "tcl", awk: "awk",
  s: "asm", asm: "asm", wat: "wasm", glsl: "glsl", vert: "glsl", frag: "glsl", wgsl: "wgsl", hlsl: "hlsl", v: "verilog", sv: "system-verilog", vhd: "vhdl", vhdl: "vhdl",
  tex: "latex", sty: "latex", vim: "viml", sol: "solidity", mmd: "mermaid", feature: "gherkin",
};

const LANGUAGE_BY_NAME: [RegExp, string][] = [
  [/^(dockerfile|containerfile)(\..+)?$|\.dockerfile$/, "dockerfile"],
  [/^(gnu)?makefile$/, "makefile"],
  [/^cmakelists\.txt$/, "cmake"],
  [/^(podfile|gemfile|rakefile|fastfile|appfile|matchfile|pluginfile|brewfile|vagrantfile|dangerfile)$/, "ruby"],
  [/^jenkinsfile$/, "groovy"],
  [/^justfile$/, "just"],
  [/^(build|workspace)(\.bazel)?$/, "python"],
  [/^(gradlew|\.(bash|zsh)(rc|_profile|env)|\.z?profile|\.envrc)$/, "bash"],
  [/^\.env(\..+)?$/, "dotenv"],
  [/^\.(editorconfig|npmrc|gitconfig|gitmodules)$/, "ini"],
  [/^\.(prettierrc|eslintrc|babelrc|swcrc)$|^(composer|flake|pipfile)\.lock$|^bun\.lock$/, "json"],
  [/^(cargo|poetry|uv)\.lock$|^pipfile$/, "toml"],
  [/^(podfile|yarn|gemfile|pubspec)\.lock$|^\.clang-format$/, "yaml"],
  [/^nginx\.conf$/, "nginx"],
  [/^(\.htaccess|httpd\.conf)$/, "apache"],
  [/^\.?vimrc$/, "viml"],
];

/** The grammar for a file in a checkout. Wider than what a preview opens as code (`isCodeFile`): there a page or a
 * drawing has its own view. */
export function patchLanguage(path: string): string | undefined {
  const name = path.slice(path.lastIndexOf("/") + 1).toLowerCase();
  const named = LANGUAGE_BY_NAME.find(([shape]) => shape.test(name))?.[1];
  if (named) return named;
  if (isCodeFile(name)) return codeFileLanguage(name);
  return Object.hasOwn(PATCH_ONLY_EXTENSIONS, extension(name)) ? PATCH_ONLY_EXTENSIONS[extension(name)] : undefined;
}
