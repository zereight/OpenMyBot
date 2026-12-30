import type { Bot } from "@/state/store";
import { isPlaceId } from "@/lib/place-chat";
import { BotWayRow } from "../BotWay";
import { Card } from "../bot-panel/rows";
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
        <div className="[&_[data-card-spacer]]:hidden"><Card><BotWayRow bot={bot} /></Card></div>
      )}
      <ReplyStyleField bot={bot} patch={patch} />
    </div>
  );
}
