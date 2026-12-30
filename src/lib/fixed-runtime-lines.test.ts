import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";

import { noticeFailure, runtimeNoticeTool } from "../../server/chat-notices";
import type { Message } from "../state/store";
import { RelayLabel } from "../components/InboxLine";
import { userError } from "../../server/user-errors";
import { activityText } from "./activity-text";
import { setLocale } from "./i18n";
import { serverErrorText } from "./server-error";

afterEach(() => setLocale("en"));

describe("fixed runtime notices", () => {

  it.each([
    ["chat.notice.acpEmpty", { provider: "Grok" }, "Grok finished without replying.", "Grok terminou sem responder."],
    ["chat.notice.piSessionSlow", undefined, "Pi is taking longer than usual to start this conversation's session. The turn goes on when Pi answers. Press Stop to cancel it.", "Clique em “Parar” para cancelar."],
    ["chat.notice.unreadMessage", undefined, "This turn ended before the model read a message sent while it ran. Send that message again.", "Envie essa mensagem novamente."],
  ] as const)("persists and renders %s", (key, params, english, portuguese) => {
    const failed = noticeFailure(key, params);
    expect(failed.message).toBe(english);
    setLocale("pt-br");
    const tool = runtimeNoticeTool(failed);
    expect(activityText(tool, tool.name)).toContain(portuguese);
  });
});

describe("handoffs and team relay bodies", () => {
  it.each([
    ["reply", "Ana replied", "Ana respondeu"],
    ["assistant", "Ana&#x27;s assistant answered", "O assistente de Ana respondeu"],
    ["told", "", ""],
  ] as const)("labels a %s without translating the sender's message", (kind, english, portuguese) => {
    const message: Message = { id: "relay-1", role: "user", kind: "text", at: 1, text: "Keep English", relay: { kind, email: "ana@example.test", name: "Ana" } };
    const render = () => renderToStaticMarkup(createElement("div", null, createElement(RelayLabel, { message }), message.text));
    expect(render()).toContain(english);
    expect(render()).toContain("Keep English");
    setLocale("pt-br");
    expect(render()).toContain(portuguese);
    expect(render()).toContain("Keep English");
    if (kind === "told") expect(render()).not.toContain("data-relay");
  });

});

it("rerenders an engine-check timeout and setup/approval refusals from the stored English", () => {
  const body = userError("serverError.engineCheck.timeout", { name: "Grok", seconds: "90" });
  const render = () => serverErrorText(body, body.error);
  expect(render()).toContain("Grok didn't answer within 90 seconds.");
  setLocale("pt-br");
  expect(render()).toContain("Grok não respondeu em 90 segundos.");
  for (const key of ["serverError.setup.noTools", "serverError.setup.missingConversation", "serverError.setup.stopOwner", "serverError.setup.hasInstructions", "serverError.setup.started", "serverError.setup.someoneElse", "serverError.approval.allThreads", "serverError.approval.pending", "serverError.approval.provider"] as const) {
    const refusal = userError(key);
    expect(serverErrorText(refusal, refusal.error)).not.toBe(refusal.error);
    setLocale("en");
    expect(serverErrorText(refusal, refusal.error)).toBe(refusal.error);
    setLocale("pt-br");
  }
});
