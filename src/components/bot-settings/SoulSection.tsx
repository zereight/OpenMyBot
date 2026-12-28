import type { Bot } from "@/state/store";
import { isPlaceId } from "@/lib/place-chat";
import { BotWay } from "../BotWay";
import { SoulField } from "../SoulField";
import { useBotEditor } from "./BotEditorContext";
import { ProposalStatus } from "./ProposalStatus";
import { ReplyStyleField } from "./ReplyStyleField";
import type { BotPatch } from "./useBotSettingsDerived";
import { t } from "@/lib/i18n";

export function SoulSection({ bot, patch }: { bot: Bot; patch: (patch: BotPatch) => void }) {
  const { draft } = useBotEditor();
  return (
    <div className="flex flex-col gap-4">
      <p className="text-[13px] leading-relaxed text-ink-secondary">
        {t("botSettings.soul.description")}
      </p>
      <ProposalStatus bot={bot} kind="chief" />
      <SoulField bot={bot} onPatch={patch} />
      {!draft && !isPlaceId(bot.id) && (
        <section className="flex flex-col gap-3">
          <h3 className="text-[13px] font-medium text-ink">{t("botWay.title")}</h3>
          <BotWay bot={bot} />
        </section>
      )}
      <ReplyStyleField bot={bot} patch={patch} />
    </div>
  );
}
