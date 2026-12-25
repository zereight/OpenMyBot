import { useEffect } from "react";
import { BotAvatar, MausAvatar } from "@/components/Avatar";
import { brand, productName } from "@/lib/brand";
import { ConnectAiPlaceContext, useConnectAiSteps } from "@/lib/connect-ai-events";
import { DEFAULT_BOT_NAME, myDefaultBot, useViewerEmail } from "@/lib/default-bot";
import { PRIVACY_DOCS_URL } from "@/lib/app-links";
import { t } from "@/lib/i18n";
import { aiWorks } from "@/lib/onboarding";
import { isPi } from "@/lib/pi-engine";
import type { InstanceInfo } from "@/state/store";
import { sameFields, useStoreSelector } from "@/state/store-select";
import { ConnectAi } from "./ConnectAi";
import { aiRuns, useWelcomeAi } from "./welcome-ai";

const MASCOT_SIZE = 72;

export const aiReadyForChat = (instance: InstanceInfo): boolean => isPi(instance) && aiRuns(instance) && instance.aiTest !== "failed";

export function FirstAiScreen({ onConnected, onLater, usageData, onUsageData }: {
  onConnected: () => void; onLater: () => void; usageData: boolean | null; onUsageData: (on: boolean) => void;
}) {
  const state = useStoreSelector((s) => ({ bots: s.bots, instances: s.instances }), sameFields);
  const maus = myDefaultBot(state.bots, useViewerEmail());
  const tested = useWelcomeAi(state.instances, true, "meet");
  const ready = aiWorks(tested);
  const step = useConnectAiSteps("meet");
  useEffect(() => {
    if (!state.instances.length || tested?.state === "testing") return;
    step("opened", { aiReady: ready, ...(tested ? { driverKind: tested.instance.driverKind } : {}), ...(tested?.state === "failed" ? { reason: tested.reason ?? "other" } : {}) });
  }, [state.instances.length, ready, tested, step]);
  useEffect(() => {
    if (ready) onConnected();
  }, [ready, onConnected]);
  const logo = brand().logo;
  return (
    <ConnectAiPlaceContext.Provider value="meet">
      <div className="flex min-h-full w-full flex-col items-center justify-center px-4 py-12 text-center">
        <span className="flex shrink-0" style={{ width: MASCOT_SIZE, height: MASCOT_SIZE }}>
          {logo ? (
            <img src={logo} alt="" width={MASCOT_SIZE} height={MASCOT_SIZE} className="size-full object-contain" />
          ) : maus ? (
            <BotAvatar bot={maus} size={MASCOT_SIZE} />
          ) : (
            <MausAvatar color="chrome" size={MASCOT_SIZE} label={DEFAULT_BOT_NAME} />
          )}
        </span>
        <h1 id="welcome-title" className="mt-6 max-w-[560px] text-[28px] font-normal leading-[34px] tracking-[-0.02em] text-ink">
          {t("onboarding.welcome.title", { app: productName() })}
        </h1>
        <p className="mt-2 max-w-[420px] text-[14px] leading-5 text-ink-secondary">{t("onboarding.welcome.connect")}</p>
        <div data-first-ais="" className="mt-8 flex w-[420px] max-w-full flex-col items-center"><ConnectAi tested={tested} /></div>
        <p className="mt-3 text-[13px] leading-[18px] text-ink-secondary">
          <button type="button" data-welcome-later="" onClick={() => { step("later"); onLater(); }} className="rounded transition-colors hover:text-ink">{t("onboarding.meet.setupLater")}</button>
        </p>
        {usageData !== null && <label className="mt-8 flex max-w-[420px] cursor-pointer items-start gap-2 text-left text-[12px] leading-[18px] text-ink-secondary">
          <input type="checkbox" data-welcome-usage-data="" checked={usageData} onChange={(event) => onUsageData(event.target.checked)} className="mt-0.5 size-3.5 shrink-0 accent-accent" />
          <span>
            {t("onboarding.welcome.usageData")}{" · "}
            <a href={PRIVACY_DOCS_URL} target="_blank" rel="noopener noreferrer" className="text-accent-text hover:underline">{t("onboarding.welcome.usageDataLink")}</a>
          </span>
        </label>}
      </div>
    </ConnectAiPlaceContext.Provider>
  );
}
