import { useEffect, useRef, useState } from "react";
import { t } from "@/lib/i18n";
import { useOwnerOrAdmin } from "@/lib/use-owner-or-admin";
import type { Bot, BotAnnouncement } from "@/state/store";
import { useStoreDispatch } from "@/state/store-select";
import {
  parseToolGuardrails,
  type ToolGuardrailMode,
  type ToolGuardrailRule,
} from "../../../shared/tool-guardrails";
import { ConfirmDialog } from "../ConfirmDialog";
import { Segmented, Switch } from "../SettingsPrimitives";
import { useBotEditor } from "./BotEditorContext";

function ruleScope(rule: ToolGuardrailRule): string {
  const patterns = [...(rule.match?.patterns ?? []), ...(rule.match?.allPatterns ?? [])];
  return [rule.tools.join(", "), ...(patterns.length ? [patterns.join(", ")] : [])].join(" · ");
}

export function ToolGuardrailsCard({ bot }: { bot: Bot }) {
  const { request } = useBotEditor();
  const dispatch = useStoreDispatch();
  const admin = useOwnerOrAdmin();
  const canEdit = admin === true;
  const saved = parseToolGuardrails(bot.toolGuardrails);
  const rules = saved.ok ? saved.rules ?? [] : [];
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const alive = useRef(true);
  const pending = useRef(false);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  const save = async (next: ToolGuardrailRule[]) => {
    if (pending.current || !canEdit) return;
    pending.current = true;
    setSaving(true);
    setError(null);
    try {
      const response = await request<{ bot?: BotAnnouncement }>(`/api/bots/${bot.id}`, {
        method: "PATCH",
        body: JSON.stringify({ toolGuardrails: next.length ? next : null }),
      });
      if (response?.bot) dispatch({ type: "botPatched", bot: response.bot });
    } catch (cause) {
      if (alive.current) setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      pending.current = false;
      if (alive.current) setSaving(false);
    }
  };

  const toggle = (id: string) =>
    void save(rules.map((rule) => (rule.id === id ? { ...rule, enabled: rule.enabled === false } : rule)));

  const setMode = (id: string, mode: ToolGuardrailMode) => {
    const current = rules.find((rule) => rule.id === id);
    if (!current || current.enabled === false || (current.mode ?? "enforce") === mode) return;
    void save(rules.map((rule) => {
      if (rule.id !== id) return rule;
      if (mode === "log") return { ...rule, mode: "log" };
      const { mode: _omitted, ...rest } = rule;
      return rest;
    }));
  };

  const remove = async (id: string) => {
    await save(rules.filter((rule) => rule.id !== id));
    if (alive.current) setRemoving(null);
  };

  return <div className="rounded-xl bg-card p-4" data-testid="access-tool-guardrails">
    <div className="text-[15px] font-medium text-ink">{t("botAccess.guardrails.title")}</div>
    <p className="mt-0.5 text-[13px] text-ink-secondary">{t("botAccess.guardrails.description")}</p>
    {admin === false && <p className="mt-1 text-[12px] text-ink-secondary">{t("botAccess.guardrails.adminsOnly")}</p>}
    {!saved.ok ? (
      <p role="alert" className="mt-3 text-[12px] text-danger">{t("botAccess.guardrails.invalid", { error: saved.error })}</p>
    ) : rules.length === 0 ? (
      <div className="mt-3 rounded-lg bg-inset px-3 py-2 text-[12px] text-ink-secondary">{t("botAccess.guardrails.empty")}</div>
    ) : (
      <div className="mt-3 divide-y divide-hairline/40 overflow-hidden rounded-lg border border-hairline/40">
        {rules.map((rule) => {
          const on = rule.enabled !== false;
          const mode: ToolGuardrailMode = rule.mode === "log" ? "log" : "enforce";
          return <div key={rule.id} data-guardrail={rule.id} className="px-3 py-2.5">
            <div className={on ? "" : "opacity-60"}>
              <div className="flex flex-wrap items-center gap-2">
                <span className="break-all font-mono text-[13px] text-ink">{rule.id}</span>
                {mode === "log" && <span className="rounded-full bg-control px-2 py-0.5 text-[11px] font-medium text-ink-secondary">{t("botAccess.guardrails.logOnly")}</span>}
              </div>
              <div className="mt-0.5 text-[12px] text-ink-secondary">{rule.message}</div>
              <div className="mt-0.5 truncate font-mono text-[11px] text-ink-tertiary" title={JSON.stringify({ tools: rule.tools, match: rule.match })}>{ruleScope(rule)}</div>
            </div>
            <div className="mt-2.5 flex flex-wrap items-center justify-between gap-2">
              <Segmented
                value={mode}
                label={t("botAccess.guardrails.modeLabel", { id: rule.id })}
                disabled={saving || !canEdit || !on}
                onChange={(nextMode) => setMode(rule.id, nextMode)}
                options={[
                  { value: "enforce", label: t("botAccess.guardrails.modeEnforce") },
                  { value: "log", label: t("botAccess.guardrails.modeLog") },
                ]}
              />
              <div className="flex items-center gap-2">
                <Switch
                  checked={on}
                  disabled={saving || !canEdit}
                  aria-label={t("botAccess.guardrails.toggle", { id: rule.id })}
                  onClick={() => toggle(rule.id)}
                  className="shrink-0"
                />
                <button
                  type="button"
                  disabled={saving || !canEdit}
                  aria-label={t("botAccess.guardrails.removeLabel", { id: rule.id })}
                  onClick={() => setRemoving(rule.id)}
                  className="shrink-0 rounded-md px-2 py-1 text-[12px] text-ink-secondary hover:bg-danger/10 hover:text-danger disabled:opacity-50"
                >
                  {t("botAccess.guardrails.remove")}
                </button>
              </div>
            </div>
          </div>;
        })}
      </div>
    )}
    {bot.busy && <p className="mt-2 text-[12px] text-ink-secondary">{t("botAccess.nextTurn")}</p>}
    {error && <p role="alert" className="mt-2 text-[12px] text-danger">{error}</p>}
    <ConfirmDialog
      open={removing !== null}
      title={t("botAccess.guardrails.removeTitle", { id: removing ?? "" })}
      body={t("botAccess.guardrails.removeBody")}
      confirmLabel={t("botAccess.guardrails.remove")}
      pending={saving}
      onCancel={() => { if (!saving) setRemoving(null); }}
      onConfirm={() => { if (removing) void remove(removing); }}
    />
  </div>;
}
