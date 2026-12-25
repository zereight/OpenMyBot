import { Check, LoaderCircle, RefreshCw, X } from "lucide-react";
import { EngineSetup } from "@/components/EngineSetup";
import { useConnectAiPlace, useDialogOpened } from "@/lib/connect-ai-events";
import { t } from "@/lib/i18n";
import { engineDisplayName } from "@/lib/engine-name";
import { aiWorks } from "@/lib/onboarding";
import { isPi } from "@/lib/pi-engine";
import { useStoreSelector } from "@/state/store-select";
import type { WelcomeAiNow } from "./welcome-ai";

export function ConnectAi({ tested }: { tested: WelcomeAiNow | null }) {
  const instances = useStoreSelector((state) => state.instances);
  if (tested && aiWorks(tested)) return (
    <p role="status" data-ai-connected className="animate-rise flex items-center gap-2 text-[14px] text-success">
      <Check size={15} strokeWidth={2.5} aria-hidden="true" />
      {t(tested.state === "passed" ? "onboarding.engines.answered" : "onboarding.engines.connected", { name: engineDisplayName(tested.instance) })}
    </p>
  );
  if (tested?.state === "testing") return (
    <p role="status" data-ai-checking className="animate-rise flex items-center gap-2 text-[14px] text-ink-secondary">
      <LoaderCircle size={15} aria-hidden="true" className="shrink-0 animate-spin" />
      {t("onboarding.engines.checkingAnswer", { name: engineDisplayName(tested.instance) })}
    </p>
  );
  if (tested) return (
    <div role="alert" data-ai-silent className="animate-rise w-full rounded-2xl bg-warning/10 px-4 py-3 text-left text-[13px] leading-relaxed text-ink">
      <p data-ai-reason>{tested.error ?? t("onboarding.engines.noAnswer", { name: engineDisplayName(tested.instance) })}</p>
      <button type="button" onClick={tested.retry}
        className="-mx-2 mt-1.5 flex items-center gap-1.5 rounded-full px-2 py-1 text-[13px] font-medium text-ink transition-colors hover:bg-ink/[0.06]">
        <RefreshCw size={12} aria-hidden="true" />
        {t("common.checkAgain")}
      </button>
    </div>
  );
  return (
    <div className="flex w-full flex-col gap-3 text-left">
      {instances.filter(isPi).map((instance) => <EngineSetup key={instance.instanceId} instance={instance} />)}
    </div>
  );
}

export function ConnectAiDialog({ tested, onClose }: { tested: WelcomeAiNow | null; onClose: () => void }) {
  useDialogOpened(useConnectAiPlace());
  return (
    <div
      className="ui-scrim fixed inset-0 z-[60] flex items-center justify-center p-4"
      onMouseDown={(event) => { if (event.target === event.currentTarget) onClose(); }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="connect-ai-title"
        data-connect-ai=""
        onKeyDown={(event) => {
          if (event.key !== "Escape") return;
          event.preventDefault();
          event.stopPropagation();
          onClose();
        }}
        className="ui-modal animate-pop-in flex max-h-[min(640px,calc(100vh-32px))] w-[440px] max-w-full flex-col overflow-hidden text-left"
      >
        <div className="flex h-[52px] shrink-0 items-center justify-between pl-4 pr-3">
          <h2 id="connect-ai-title" className="text-[14px] font-semibold leading-[22px] text-ink">{t("onboarding.meet.connectAi")}</h2>
          <button type="button" autoFocus onClick={onClose} aria-label={t("common.close")} title={t("common.close")}
            className="flex size-7 items-center justify-center rounded-full text-ink-secondary transition-colors hover:bg-ink/[0.06] hover:text-ink">
            <X size={16} />
          </button>
        </div>
        <div className="ui-modal-divider shrink-0" />
        <div className="min-h-0 overflow-y-auto p-4 [scrollbar-width:thin]">
          <ConnectAi tested={tested} />
        </div>
      </div>
    </div>
  );
}
