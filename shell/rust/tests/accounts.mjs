import { createServer } from "node:http";

const TOKEN = "account-token-for-a-test-only";
const user = { id: "user-1", email: "ada@example.com" };
const installations = [];
const routes = {
  "GET /healthz": () => ({ ok: true, service: "openmausbot-control-plane" }),
  "POST /api/auth/email-otp/send-verification-otp": () => ({ success: true }),
  "POST /api/auth/sign-in/email-otp": ({ body }) => (body.otp === "12345678" ? { user, token: "raw" } : null),
  "POST /api/auth/sign-out": () => ({ success: true }),
  "GET /v1/installations": () => ({ installations }),
  "POST /v1/installations": ({ body }) => {
    const installation = { id: "11111111-1111-4111-8111-111111111111", clientInstanceId: body.clientInstanceId, name: body.name, platform: body.platform, appVersion: body.appVersion };
    installations.push(installation);
    return { installation, credential: `omb_install_${"a".repeat(22)}.${"b".repeat(43)}`, credentialExpiresAt: null };
  },
};
const server = createServer(async (request, response) => {
  let text = "";
  for await (const chunk of request) text += chunk;
  const route = `${request.method} ${request.url}`;
  if (route.startsWith("DELETE ")) {
    if (request.url.startsWith("/v1/installations/1111")) installations.length = 0;
    return response.writeHead(204).end();
  }
  const answer = routes[route]?.({ body: text ? JSON.parse(text) : null });
  const signedIn = request.url.endsWith("/sign-in/email-otp") && answer;
  response.writeHead(answer ? 200 : 400, { "content-type": "application/json", ...(signedIn && { "set-auth-token": TOKEN }) });
  response.end(JSON.stringify(answer ?? { error: "invalid_otp" }));
});
server.listen(0, "127.0.0.1", () => console.log(`http://127.0.0.1:${server.address().port}`));
