import { t } from "@/lib/i18n";
import { setSkillPinned, usePinnedSkills } from "@/lib/pinned-skills";
import { useStoreRef } from "@/state/store-ref";
import { MAX_PINNED_SKILLS } from "../../shared/skill-command";
import { SettingRow, SettingsEmptyRow, SettingsGroup, SettingsRows } from "./SettingsPrimitives";

export function PinnedSkillsSettings() {
  const pinned = usePinnedSkills(), store = useStoreRef();
  return (
    <SettingsGroup label={t("settings.pinnedSkills.title")} block="pinned-skills" description={t("settings.pinnedSkills.short")}
      footnote={t("settings.pinnedSkills.help", { max: MAX_PINNED_SKILLS })}>
      <SettingsRows>
        {pinned.length === 0 && <SettingsEmptyRow>{t("settings.pinnedSkills.empty")}</SettingsEmptyRow>}
        {pinned.map((name) => (
          <SettingRow key={name} title={`/${name}`}>
            <button type="button" data-danger="" className="settings-quiet cursor-pointer" onClick={() => void setSkillPinned(store, name, false)}>
              {t("settings.pinnedSkills.unpin")}
            </button>
          </SettingRow>
        ))}
      </SettingsRows>
    </SettingsGroup>
  );
}
