import { afterEach, describe, expect, it } from "vitest";
import { setLocale } from "./i18n";
import { activityText, noticeText, routineLineText } from "./activity-text";
import { serverErrorText } from "./server-error";
import { modelOptionLabel } from "./model-label";
import { localizedCard } from "./widget-text";
import { CHAT_NOTICE, chatNotice, noticeFailure, noticeLine } from "../../server/chat-notices";
import { userError } from "../../server/user-errors";
import { engineFailure, plainFailure } from "../../server/drivers/engine-errors";
import type { WidgetPayload } from "../../shared/widget";

afterEach(() => setLocale("en"));
const secret = `sk-ant-${"Ab1c".repeat(9)}`;

describe("fixed server words", () => {
  it("keeps canonical English and string params for ACP cancellation failures", () => {
    for (const [key, english] of [
      ["chat.notice.acpRestarted", "Grok was restarted because a session sharing its process ignored Stop"],
      ["chat.notice.acpStopFailed", "Grok ignored Stop and its process could not be ended"],
    ] as const) {
      const failed = noticeFailure(key, { provider: "Grok" });
      expect(failed).toEqual({ message: english, text: { key, params: { provider: "Grok" } } });
      expect(noticeText(key, failed.message, failed.text.params)).toBe(english);
      setLocale("pt-br");
      expect(noticeText(key, failed.message, failed.text.params)).toContain("ignorou “Parar”");
      setLocale("en");
    }
  });

  it.each(["128", undefined])("codes a tool-count refusal with limit %s, without an English part param", (limit) => {
    const raw = "provider error";
    const failed = engineFailure("Grok", limit ? `maximum ${limit} tools` : raw, { kind: "tool_count" })!;
    expect(failed.text?.key).toBe(limit ? "chat.notice.toolCount" : "chat.notice.toolCountUnknown");
    expect(Object.values(failed.text?.params ?? {}).every((value) => typeof value === "string")).toBe(true);
    expect(failed.message).toContain("so nothing ran.");
    setLocale("pt-br");
    expect(noticeText(failed.text?.key, failed.message, failed.text?.params)).toContain("Nada foi executado.");
  });

  it("preserves tool-count codes on the chat-completions error boundary", () => {
    const raw = "maximum 128 tools";
    expect(plainFailure("Grok", raw)).toEqual(engineFailure("Grok", raw));
    expect(plainFailure("Grok", "technical error")).toEqual({ message: "technical error" });
  });

  it("resolves only declared reference params, and scrubs both params and fallbacks", () => {
    const line = noticeLine("chat.notice.goalRetry", { name: "Scout", why: "chat.notice.part.dispatchFailed" });
    expect(line.text).toBe("Scout's turn did not settle (dispatch failed) — retrying once.");
    setLocale("pt-br");
    expect(noticeText(line.textCode, line.text, line.textParams)).toBe("A sessão de Scout não terminou como esperado (não foi possível iniciar) — tentando mais uma vez.");
    const providerFailure = noticeLine("chat.notice.goalRetry", { name: "Scout", why: "chat.notice.part.providerFailed" });
    expect(noticeText(providerFailure.textCode, providerFailure.text, providerFailure.textParams))
      .toBe("A sessão de Scout não terminou como esperado (o provedor falhou) — tentando mais uma vez.");
    expect(chatNotice("chat.notice.goalWaiting", { name: "chat.notice.part.dispatchFailed" })).toContain("chat.notice.part.dispatchFailed");
    for (const line of [noticeLine("chat.notice.goalWorking", { name: secret, turn: "1", max: "13" }), noticeFailure("chat.notice.acpRestarted", { provider: secret })]) {
      expect(JSON.stringify(line)).not.toContain(secret);
    }
  });

  it("uses separate complete lines for singular and plural waits", () => {
    setLocale("pt-br");
    for (const [key, minutes, expected] of [["chat.notice.goalBusyOneAgain", "1", "minuto"], ["chat.notice.goalBusyManyAgain", "30", "minutos"]] as const) {
      const line = noticeLine(key, { name: "Scout", minutes });
      expect(routineLineText(line.textCode, line.text, line.textParams)).toBe(`Scout continuou trabalhando por ${minutes} ${expected} — envie o objetivo novamente quando o bot estiver livre.`);
    }
  });

  it("does not leave an English generic teammate inside a translated line", () => {
    setLocale("pt-br");
    expect(activityText({ nameCode: "chat.notice.unknownTeammateWorking" }, CHAT_NOTICE["chat.notice.unknownTeammateWorking"]))
      .toBe("Parou aqui — um colega continua trabalhando; abra para parar esse trabalho também");
  });

  it("words approval prefixes without translating the title", () => {
    const line = noticeLine("chat.notice.approve", { what: "Send the draft" });
    expect(line.text).toBe("Approve: Send the draft");
    setLocale("pt-br");
    expect(noticeText(line.textCode, line.text, line.textParams)).toBe("Aprovar: Send the draft");
  });

  it("words a generic Chief conflict without gendered fallback params", () => {
    setLocale("pt-br");
    const body = userError("serverError.owner.unassignedChiefConflict");
    expect(serverErrorText(body, body.error)).toBe("Essa pessoa já tem um chefe de gabinete. Remova a coroa de um deles primeiro.");
    const named = userError("serverError.owner.choose", { team: secret });
    expect(JSON.stringify(named)).not.toContain(secret);
    expect(serverErrorText(named, named.error)).not.toContain(secret);
  });

  it("words a recursive backup link refusal while keeping its path as redacted string data", () => {
    const body = userError("serverError.backup.recursiveLink", { path: "workspaces/ws/project/loop" });
    expect(body.error).toBe("Cannot back up a symbolic link to the folder that contains it: workspaces/ws/project/loop");
    expect(serverErrorText(body, body.error)).toBe(body.error);
    setLocale("pt-br");
    expect(serverErrorText(body, body.error)).toBe("Não é possível incluir no backup um link simbólico para a pasta que o contém: workspaces/ws/project/loop");
    expect(JSON.stringify(userError("serverError.backup.recursiveLink", { path: secret }))).not.toContain(secret);
  });

  it.each([
    ["serverError.decider.accountRequired", "Add your Cloudflare account ID with the token."],
    ["serverError.decider.keyRequired", "Save a Cloudflare Workers AI, Jev or OpenRouter key before turning on fast decisions."],
    ["serverError.decider.jevRejected", "Jev rejected this key. Check it at typesafe.ai and paste it again."],
    ["serverError.decider.workersRejected", "Cloudflare rejected this token. Check that it has Workers AI permission and belongs to this account ID."],
    ["serverError.decider.routerRejected", "OpenRouter rejected this key. Check it at openrouter.ai/keys and paste it again."],
    ["serverError.decider.accountId", "A Cloudflare account ID is 32 letters and digits."],
  ] as const)("keeps the HEAD English of the sibling refusal %s in the renderer", (key, headText) => {
    const body = userError(key);
    setLocale("en");
    expect(body.error).toBe(headText);
    expect(serverErrorText(body, body.error)).toBe(headText);
  });

  it("translates only the app-owned agent-default sentinel", () => {
    expect(modelOptionLabel({ id: "agent-default", label: "Agent default" })).toBe("Agent default");
    setLocale("pt-br");
    expect(modelOptionLabel({ id: "agent-default", label: "Agent default" })).toBe("Padrão do agente");
    expect(modelOptionLabel({ id: "other", label: "Agent default" })).toBe("Agent default");
    expect(modelOptionLabel({ id: "agent-default", label: "Vendor default" })).toBe("Vendor default");
  });
});

describe("inbox reasons on the brief", () => {

  it.each(["due", "askDue", "dueAmount", "askDueAmount", "waiting.due", "waiting.askDue", "waiting.dueAmount", "waiting.askDueAmount"])("formats an ISO deadline for %s without rewriting its params or its English", (shape) => {
    const params = { ask: "confirmar", deadline: "2026-10-30", amount: "1,200", amountValue: "1200" };
    const payload: WidgetPayload = { v: 1, root: { id: "deadline", type: "text", value: "English fallback", i18n: { value: { key: `brief.inbox.${shape}`, params } } } };
    expect(localizedCard(payload, true)).toBe(payload);
    setLocale("pt-br");
    expect(localizedCard(payload, true).root.value).toContain("30 de out. de 2026");
    expect(params.deadline).toBe("2026-10-30");
    expect(localizedCard(payload, false)).toBe(payload);
  });

  it.each(["amanhã", "October 30, 2026", "2026-13-30", "2026-02-30", "2026-10-30Tinvalid"])("keeps the free-form or invalid deadline %s as data", (deadline) => {
    const payload: WidgetPayload = { v: 1, root: { id: "deadline", type: "text", value: "English fallback", i18n: { value: { key: "brief.inbox.due", params: { deadline } } } } };
    setLocale("pt-br");
    expect(localizedCard(payload, true).root.value).toContain(deadline);
  });

  it("formats ISO timestamps in the renderer's time zone and date-only values without a day shift", () => {
    setLocale("pt-br");
    for (const deadline of ["2026-10-30", "2026-10-30T12:00:00Z"]) {
      const payload: WidgetPayload = { v: 1, root: { id: "deadline", type: "text", value: deadline, i18n: { value: { key: "brief.inbox.due", params: { deadline } } } } };
      const options: Intl.DateTimeFormatOptions = { dateStyle: "medium", ...(deadline.length === 10 ? { timeZone: "UTC" } : {}) };
      expect(localizedCard(payload, true).root.value).toContain(new Intl.DateTimeFormat("pt-BR", options).format(new Date(deadline)));
      setLocale("en");
      expect(localizedCard(payload, true)).toBe(payload);
      setLocale("pt-br");
    }
  });

});

