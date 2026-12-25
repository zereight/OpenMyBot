import { useStoreSelector } from "@/state/store-select";
import { t } from "@/lib/i18n";
import { isPi } from "@/lib/pi-engine";
import { engineDisplayName } from "@/lib/engine-name";
import { CliUpdatesProvider, EngineUpdate } from "./CliUpdates";
import { RefreshEngines, engineReady } from "./EngineLibrary";
import { EngineSetup, EngineWarningNotice } from "./EngineSetup";
import { InstanceProviderMark } from "./ProviderIcons";
import { SettingsGroup, SettingsMark, SettingsRows, StatusDot } from "./SettingsPrimitives";

export function PiSettings() {
  const instances = useStoreSelector((state) => state.instances);
  return (
    <CliUpdatesProvider>
      <SettingsGroup label={t("settings.ai.providers")} actions={<RefreshEngines />}>
        <SettingsRows icons>
          {instances.filter(isPi).map((instance) => {
            const ready = engineReady(instance);
            const facts = [t(ready ? "settings.ai.ready" : "settings.ai.notSetUp"), instance.snapshot.version, instance.cli].filter(Boolean).join(" · ");
            return (
              <div key={instance.instanceId} data-pi-engine={instance.instanceId}>
                <div className="flex min-h-16 items-center gap-3 px-4 py-3">
                  <SettingsMark><InstanceProviderMark instance={instance} size={18} subtle /></SettingsMark>
                  <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span className="truncate text-[14px] leading-5 text-ink">{engineDisplayName(instance)}</span>
                    <span className="truncate text-[13px] leading-[18px] text-ink-secondary" title={facts}><StatusDot tone={ready ? "success" : null} />{facts}</span>
                  </span>
                </div>
                <div className="flex flex-col gap-3 pl-[60px] pr-4 [&:not(:empty)]:pb-4">
                  {!ready && <EngineSetup instance={instance} unframed />}
                  <EngineUpdate instance={instance} />
                  {instance.snapshot.warning && <EngineWarningNotice warning={instance.snapshot.warning} />}
                </div>
              </div>
            );
          })}
        </SettingsRows>
      </SettingsGroup>
    </CliUpdatesProvider>
  );
}
