import { useState } from "react";
import { useStoreActions, useStoreSelector } from "@/state/store-select";
import { EngineSetup } from "@/components/EngineSetup";
import { WindowDragStrip } from "@/components/DesktopCapabilities";
import { isPi } from "@/lib/pi-engine";
import { t } from "@/lib/i18n";
import { productName } from "../lib/brand";

export function NoEngines() {
  const instances = useStoreSelector((state) => state.instances);
  const { refreshInstances } = useStoreActions();
  const [rechecking, setRechecking] = useState(false);
  const recheck = async () => {
    setRechecking(true);
    try {
      await refreshInstances();
    } finally {
      setRechecking(false);
    }
  };

  if (window.ogb?.remoteClient?.active === true) {
    return (
      <main className="relative flex h-full min-w-0 flex-1 items-center justify-center bg-app px-6">
        <WindowDragStrip />
        <div className="max-w-[520px] rounded-2xl border border-hairline/40 bg-card p-6 text-center">
          <h1 className="text-[20px] font-semibold text-ink">{t("noEngines.remote.title")}</h1>
          <p className="mt-2 text-[14px] leading-relaxed text-ink-secondary">{t("noEngines.remote.body", { app: productName() })}</p>
          <button onClick={() => void recheck()} disabled={rechecking} className="mt-5 rounded-lg bg-raised px-3 py-2 text-[13px] text-ink hover:bg-raised-hover disabled:opacity-60">
            {t(rechecking ? "common.checking" : "common.checkAgain")}
          </button>
        </div>
      </main>
    );
  }

  return (
    <main className="relative flex h-full min-w-0 flex-1 flex-col overflow-y-auto bg-app">
      <WindowDragStrip />
      <div className="mx-auto w-full max-w-[560px] px-6 py-12">
        <h1 className="text-[20px] font-semibold text-ink">{t("noEngines.title")}</h1>
        <p className="mt-1.5 text-[14px] leading-relaxed text-ink-secondary">{t("noEngines.intro", { app: productName() })}</p>
        <div className="mt-6 flex flex-col gap-2.5">
          {instances.filter(isPi).map((instance) => <EngineSetup key={instance.instanceId} instance={instance} />)}
        </div>
      </div>
    </main>
  );
}
