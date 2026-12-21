import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { redactSecretsInText } from "./redact.ts";

const VECTORS = fileURLToPath(new URL("./redact.vectors.json", import.meta.url));

const a = (count: number) => "a".repeat(count);
const jwt = `eyJ${a(8)}.${a(8)}.${a(8)}`;
const pem = (kind: string, body: string) => `-----BEGIN ${kind}PRIVATE KEY-----${body}-----END ${kind}PRIVATE KEY-----`;

const keys = [
  `omd_${a(43)}`, `omg_${a(43)}`, `omd_${a(44)}`, `omd_${a(42)}`, `omd_${a(43)}.`,
  `sk-${a(16)}`, `sk-${a(15)}`, `sk-ant-${a(16)}`, `sk-proj-${a(12)}`, `xsk-${a(16)}`, `x-sk-${a(16)}`, `x_sk-${a(16)}`,
  `sk_live_${a(16)}`, `rk_test_${a(16)}`, `sk_prod_${a(16)}`,
  `xai-${a(20)}`, `gsk_${a(40)}`, `gsk_${a(39)}`, `csk-${a(32)}`, `LLM|123456|${a(16)}`, `LLM|12345|${a(16)}`, `llm|123456|${a(16)}`,
  `hf_${a(30)}`, `pypi-AgE${a(82)}`, `ghp_${a(20)}`, `gho_${a(20)}`, `ghu_${a(20)}`, `ghs_${a(20)}`, `ghr_${a(20)}`, `ghx_${a(20)}`,
  `github_pat_${a(20)}`, `glpat-${a(20)}`, `gldt-${a(20)}.ab.cd`, `glrt-${a(20)}`, `glrtr-${a(20)}.x..y`,
  `xoxb-${a(20)}`, `xoxz-${a(20)}`, `xapp-1-${a(20)}`, `xapp-a-${a(20)}`,
  `AKIA${"A".repeat(16)}`, `ASIA${"0".repeat(16)}`, `AKIA${"A".repeat(17)}`, `AKIA${"A".repeat(16)}é`, `AKIA${a(16)}`,
  `AIza${a(30)}`, `npm_${a(20)}`, `ntn_${a(46)}`, `ntn_${a(47)}`, `pplx-${a(48)}`, `pplx-${a(48)}-`, `whsec_${a(20)}`,
  `SG.${a(22)}.${a(43)}`, `SG.${a(22)}.${a(44)}`, `bak_${a(20)}`,
];

const texts = [
  "", "short", "1234567", "12345678", "😀😀😀k=", "😀😀😀😀", "nothing secret in this sentence",
  ...keys,
  ...keys.slice(0, 12).map((key) => `export KEY ${key} and ${key}, then more`),
  `é${keys[5]}`, `한${keys[24]}`, `😀${keys[24]}😀`,
  jwt, `x ${jwt} y`, `a${jwt}`, `_${jwt}`, `-${jwt}`, `é${jwt}`, `${jwt}---`, `${jwt}_`, `${jwt}.more`, `eyJ${a(7)}.${a(8)}.${a(8)}`,
  `eyJ${a(8)}.${a(7)}.${a(8)}`, `eyJ${a(8)}.${a(8)}.${a(7)}`, `eyJ${a(8)}.${a(8)}.${a(7)}-`, `eyJ${a(8)}.${a(8)}`, `eyJeyJ${a(8)}.${a(8)}.${a(8)}`,
  `eyJ${a(8)}-${jwt}`, `${jwt} ${jwt}`, `eyJ${a(8)}.eyJ${a(8)}.${a(8)}.${a(8)}`, "eyJ", "xxxxxeyJ",
  pem("", "\nMIIEbody\n"), pem("RSA ", "\r\n MIIE body \r\n"), pem("EC ", ""), pem("", "\uFEFF\u00A0MIIE\u2028\u3000"), pem("", "\u0085MIIE\u0085"),
  pem("", "\u200BMIIE\u200B"), pem("rsa ", "MIIEbody"), `a ${pem("", "one")} b ${pem("OPENSSH ", "two")} c`, "-----BEGIN PRIVATE KEY-----\nMIIEnoend",
  `${pem("", "one")} -----BEGIN PRIVATE KEY-----\nopen`, "-----BEGIN PRIVATE KEY----------END RSA PRIVATE KEY-----",
  pem("", "«redacted 12 chars»"), pem("", "«redacted  chars»"), pem("", `😀${a(4)}😀`),
  `Authorization: Bearer ${a(12)}`, `Bearer ${a(11)}`, `bearer ${a(12)}`, `Bearer\t\n${a(12)}.b_c~d+e/f=g-`, `xBearer ${a(12)}`, `Bearer\u00A0${a(12)}`,
  `Bearer\uFEFF${a(12)}`, `Bearer\u0085${a(12)}`, `Bearer ${a(12)}é${a(12)}`,
  "Authorization: Basic dXNlcjpwYXNz", "authorization = 'basic dXNlcjpwYXNz=='", "\"Authorization\": \"Basic dXNl\"", "Authorization: Basic dXNlcjpwYXNz.x",
  "Basic configuration", "Authorization: Basic abc", "AUTHORIZATION:BASIC dXNlcjpwYXNz===",
  "api_key=abcdefgh", "api-key: abcdefgh", "APIKEY = \"abcdefgh\"", "apikeys='abcdefgh'", "secret=abcdefg", "secret=\"abcdefgh'", "token: 'abcdefgh'",
  "password: leave blank here", "passwd=abcdefgh;", "authorization=abcdefgh", "auth_token=abcdefgh", "auth-token=abcdefgh", "access_key=abcdefgh",
  "private-key=abcdefgh", "MY_SERVICE_API_KEY=abcdefgh", "x-token=abcdefgh", "xtoken=abcdefgh", "9token=abcdefgh", "étoken=abcdefgh", "TOKEN=abcdefgh",
  "tokens =\n abcdefgh", "token\"=abcdefgh", "token'  :  'abcdefgh'", "\"password\": \"abcd.efgh~+/=-\"", "\u017Fecret=abcdefgh", "to\u212Aen=abcdefgh",
  "secret=«redacted 8 chars»", "token=abcdefgh token=ijklmnop", "password=\"abc def gh\"", "secret=\"abcdefgh", "secret==abcdefgh",
  "X_KEY=v", "xai-key=value", "hotkey=abc", "keyboard=abc", "MY_KEYS=abc", "my-keys='a.b'", "_key=abc", "a_key=\"abc", "a_KEY=", "é_key=abc", "a_key = abc",
  "a\u212Aey=abc", "a_\u212Aey=abc", "A_KEY=abc B_KEY=def",
  "--token abc", "--password=abc", "--passwd  'abc'", "--api-key \"abc\"", "--apikey abc", "--secret abc", "--access-key=abc", "--auth-token\tabc",
  "--token --other", "--token -x", "--token '-x'", "--tokens abc", "--TOKEN abc", "--token=abc --secret=def", "--token\u00A0abc", "--token 'abc",
  "https://user:pass@host/path", "postgres://u:p%40ss@db:5432/x", "HTTP://User:Pass@Host", "ftp://user@host", "http://host:8080/@x", "a://b:c@d e://f:g@h",
  `${a(40)}://user:pass@host`, "1http://user:pass@host", "http://user:pa ss@host", "http://user:«redacted 4 chars»@host", "http://user:pa😀ss@host",
  "http://us😀er:pass@host", "http://user:pa'ss@host", "s3+ssh.x-y://user:pa:ss@host", "http://user:\u00A0pass@host", "http://user:pass\uFEFF@host",
  `token=${keys[5]}`, `Authorization: Bearer ${jwt}`, `https://user:${keys[24]}@github.com/x.git`, `api_key="${jwt}" --token ${keys[0]}`,
  `curl -H 'Authorization: Bearer ${a(20)}' --password hunter2 https://admin:hunter2@example.test?api_key=${a(10)}&x_key=1`,
  `{"env":{"OPENAI_API_KEY":"sk-proj-${a(20)}","password":"${a(9)}"},"args":["--token","${a(5)}"]}`,
  `${pem("", `\ntoken=${a(10)}\n`)} token=${a(10)}`,
];

const computed = texts.map((text) => ({ text, redacted: redactSecretsInText(text) }));

it("redacts the shared texts the way the file gate/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "redact.ts changed what is masked. Port the same change to gate/rust/src/redact.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run shared/redact-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
