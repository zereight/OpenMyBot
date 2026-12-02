import { useState } from "react";
import { t } from "@/lib/i18n";
import type { Bot } from "@/state/store";
import { parseToolGuardrails, type ToolGuardrailRule } from "../../../shared/tool-guardrails";
import { ConfirmDialog } from "../ConfirmDialog";
import { Switch } from "../SettingsPrimitives";
import { useBotEditor } from "./BotEditorContext";

function ruleScope(rule: ToolGuardrailRule): string {
  const patterns = [...(rule.match?.patterns ?? []), ...(rule.match?.allPatterns ?? [])];
  return [rule.tools.join(", "), ...(patterns.length ? [patterns.join(", ")] : [])].join(" · ");
}

export function ToolGuardrailsCard({ bot }: { bot: Bot }) {
  const { request } = useBotEditor();
  const saved = parseToolGuardrails(bot.toolGuardrails);
  const rules = saved.ok ? saved.rules ?? [] : [];
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);

  const save = async (next: ToolGuardrailRule[]) => {
    setSaving(true); setError(null);
    try {
      await request(`/api/bots/${bot.id}`, { method: "PATCH", body: JSON.stringify({ toolGuardrails: next.length ? next : null }) });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  };
  const toggle = (id: string) => void save(rules.map((rule) => rule.id === id ? { ...rule, enabled: rule.enabled === false } : rule));
  const remove = (id: string) => { setRemoving(null); void save(rules.filter((rule) => rule.id !== id)); };

  return <div className="rounded-xl bg-card p-4" data-testid="access-tool-guardrails">
    <div className="text-[15px] font-medium text-ink">{t("botAccess.guardrails.title")}</div>
    <p className="mt-0.5 text-[13px] text-ink-secondary">{t("botAccess.guardrails.description")}</p>
    {!saved.ok ? (
      <p role="alert" className="mt-3 text-[12px] text-danger">{t("botAccess.guardrails.invalid", { error: saved.error })}</p>
    ) : rules.length === 0 ? (
      <div className="mt-3 rounded-lg bg-inset px-3 py-2 text-[12px] text-ink-secondary">{t("botAccess.guardrails.empty")}</div>
    ) : (
      <div className="mt-3 divide-y divide-hairline/40 overflow-hidden rounded-lg border border-hairline/40">
        {rules.map((rule) => {
          const on = rule.enabled !== false;
          return <div key={rule.id} data-guardrail={rule.id} className="flex items-start gap-3 px-3 py-2.5">
            <div className={`min-w-0 flex-1 ${on ? "" : "opacity-60"}`}>
              <div className="flex flex-wrap items-center gap-2">
                <span className="font-mono text-[13px] text-ink">{rule.id}</span>
                {rule.mode === "log" && <span className="rounded-full bg-control px-2 py-0.5 text-[11px] font-medium text-ink-secondary">{t("botAccess.guardrails.logOnly")}</span>}
              </div>
              <div className="mt-0.5 text-[12px] text-ink-secondary">{rule.message}</div>
              <div className="mt-0.5 truncate font-mono text-[11px] text-ink-tertiary" title={JSON.stringify({ tools: rule.tools, match: rule.match })}>{ruleScope(rule)}</div>
            </div>
            <Switch checked={on} disabled={saving} aria-label={t("botAccess.guardrails.toggle", { id: rule.id })} onClick={() => toggle(rule.id)} className="mt-0.5 shrink-0" />
            <button type="button" disabled={saving} aria-label={t("botAccess.guardrails.removeLabel", { id: rule.id })} onClick={() => setRemoving(rule.id)}
              className="shrink-0 rounded-md px-2 py-1 text-[12px] text-ink-secondary hover:bg-danger/10 hover:text-danger disabled:opacity-50">
              {t("botAccess.guardrails.remove")}
            </button>
          </div>;
        })}
      </div>
    )}
    {error && <p role="alert" className="mt-2 text-[12px] text-danger">{error}</p>}
    <ConfirmDialog
      open={removing !== null}
      title={t("botAccess.guardrails.removeTitle", { id: removing ?? "" })}
      body={t("botAccess.guardrails.removeBody")}
      confirmLabel={t("botAccess.guardrails.remove")}
      onCancel={() => setRemoving(null)}
      onConfirm={() => removing && remove(removing)}
    />
  </div>;
}
