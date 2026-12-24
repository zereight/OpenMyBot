import { useContext, useState } from "react";
import { SettingsLook } from "./SettingsPrimitives";
import { RefreshCw } from "lucide-react";
import { type InstanceInfo } from "@/state/store";
import { cn } from "@/lib/cn";
import { t } from "@/lib/i18n";
import { useStoreActions } from "@/state/store-select";
import { keyOnlyEngine } from "../../shared/engine-sign-in";

export function engineReady(instance: InstanceInfo): boolean {
  // Only found installed while its checks could not finish: its sign-in is not known yet.
  if (instance.snapshot.unverified === true) return false;
  if (instance.driverKind === "clineAgent") {
    return instance.snapshot.state === "available" && instance.snapshot.authenticated === true;
  }
  return instance.snapshot.state === "available" &&
    ((instance.access === "custom" && !keyOnlyEngine(instance)) || instance.snapshot.authenticated !== false);
}

const providers: Record<string, string> = {
  claudeAgent: "Anthropic", codex: "OpenAI", grok: "xAI", grokBuild: "xAI", grokAgent: "xAI",
  kimiAgent: "Moonshot AI", droidAgent: "Factory",
  antigravityAgent: "Google", opencodeGo: "OpenCode", qwenAgent: "Qwen",
  hermesAgent: "Nous Research", clineAgent: "Cline", copilotAgent: "GitHub", commandCodeAgent: "Command Code", minimaxCodeAgent: "MiniMax", qoderAgent: "Qoder", kiroAgent: "Amazon Web Services", devinAgent: "Cognition", piAgent: "pi.dev", mistral: "Mistral AI", mistralVibeAgent: "Mistral AI", minimax: "MiniMax", cerebras: "Cerebras", groq: "Groq", greenference: "Greenference", modelgo: "ModelGo", meta: "Meta", museCode: "Meta", freehand: "Microsoft", miniSweAgent: "SWE-agent", deepseekAgent: "DeepSeek",
};

export function providerName(instance: InstanceInfo): string {
  return providers[instance.driverKind] ?? instance.driverKind;
}

export function RefreshEngines() {
  const { refreshInstances } = useStoreActions();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [checked, setChecked] = useState(false);
  const settings = useContext(SettingsLook);
  const check = async () => {
    setBusy(true);
    setError(null);
    setChecked(false);
    try { await refreshInstances({ reportErrors: true }); setChecked(true); }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)); }
    finally { setBusy(false); }
  };
  // In Settings it is a section header's quiet button, a direct child of the header's action slot, so its text ends on
  // the card's control edge like every other quiet button; a failure is the button's tooltip and its status.
  if (settings) {
    return <button type="button" disabled={busy} onClick={() => void check()} className="settings-quiet cursor-pointer disabled:opacity-40"
      title={error ? t("engineSetup.checkFailed", { reason: error }) : undefined} aria-live="polite">
      {busy ? t("common.checking") : error ? t("common.tryAgain") : t("engines.library.refresh")}
    </button>;
  }
  return <div>
    <button type="button" disabled={busy} onClick={() => void check()} className="inline-flex shrink-0 items-center gap-1.5 rounded-lg px-2.5 py-2 text-[12px] font-medium text-ink-secondary hover:bg-control hover:text-ink focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-50">
      <RefreshCw size={13} aria-hidden="true" className={cn(busy && "animate-spin")} />
      {busy ? t("common.checking") : t("engines.library.refresh")}
    </button>
    {error && <p role="alert" className="mt-1 text-[12px] text-danger">{t("engineSetup.checkFailed", { reason: error })}</p>}
    {checked && <p role="status" className="mt-1 text-[11px] text-ink-secondary">{t("engineSetup.checked")}</p>}
  </div>;
}
