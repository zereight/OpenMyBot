import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { decryptBrowserState, encryptBrowserState } from "./browser-sites.ts";
import { redactSecretsInText } from "./redact.ts";
import { HeldSecrets, LOGINS_FILE, LOGINS_KEY_FILE, secretForms, VaultStore } from "./vault-store.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/held.vectors.json", import.meta.url));
const key = "1".repeat(64);

const values = [
  "p@ss word!'()~*<&>\"\\", "한글 비밀번호 😀", "abc", "abcd", "abcdefgh", "abcdefgh-longer", "JBSWY3DPEHPK3PXP",
  "secret-value-one", "github-token-value", "onepassword-token", "bitwarden-client", "bitwarden-password", "bws-access-token",
];
const [p0, p1, p2, p3, p4, p5, totp, secret, github, one, bwClient, bwPassword, bws] = values;
const login = (password: string) => ({ id: password, host: "example.com", username: "u", password, source: "card", bots: ["someone"], createdAt: 1, updatedAt: 1 });
const vault = {
  version: 1,
  logins: [{ ...login(p0!), totp: { secret: totp, algorithm: "SHA1", digits: 6, period: 30 } }, ...[p1, p2, p3, p4, p5].map((value) => login(value!))],
  secrets: [{ id: "s", name: "n", value: secret, source: "card", bots: "all", createdAt: 1, updatedAt: 1 }],
  github: { owner: { token: github, login: "u", savedAt: 1 } },
  onePassword: { token: one, connectedAt: 1 },
  bitwarden: { serverUrl: "https://vault.example.com", clientId: "id", clientSecret: bwClient, password: bwPassword, connectedAt: 1 },
  bitwardenSecrets: { serverUrl: "https://vault.example.com", accessToken: bws, connectedAt: 1 },
};
const texts = [...values.flatMap((value) => secretForms(value).map((form) => `<${form}>`)), "nothing here", `ab ${p2} cd`, `both ${p5} and ${p4}`];

function asNodeMasks() {
  const dataDir = mkdtempSync(join(tmpdir(), "omb-held-"));
  writeFileSync(join(dataDir, LOGINS_KEY_FILE), key);
  writeFileSync(join(dataDir, LOGINS_FILE), encryptBrowserState(JSON.stringify(vault), key));
  const store = new VaultStore({ dataDir });
  const held = new HeldSecrets(store);
  const masked = texts.map((input) => ({ input, redacted: redactSecretsInText(held.scrub(input)) }));
  const read = store.secretValues();
  rmSync(dataDir, { recursive: true });
  return { read, masked };
}

it("writes the vault and the masking server/rust reads", () => {
  const { read, masked: computed } = asNodeMasks();
  expect([...read].sort(), "the Node server does not read this vault").toEqual([...values].sort());
  if (process.env.OMB_WRITE_VECTORS === "1") {
    const sealed = encryptBrowserState(JSON.stringify(vault), key).toString("base64");
    writeFileSync(VECTORS, `${JSON.stringify({ key, sealed, texts: computed }, null, 1)}\n`);
  }
  const written = JSON.parse(readFileSync(VECTORS, "utf8"));
  const why = "The Vault or its masking changed. Port it to server/rust/src/held.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/held-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.";
  expect(JSON.parse(decryptBrowserState(Buffer.from(written.sealed, "base64"), written.key)), why).toEqual(vault);
  expect(written.texts, why).toEqual(computed);
});
