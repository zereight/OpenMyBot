import { ArrowRight } from "lucide-react";
import type { ReactNode } from "react";
import type { TranscriptItem } from "@/lib/activity-runs";
import { t } from "@/lib/i18n";
import { modelLabel } from "@/lib/model-label";
import type { Message } from "@/state/store";
import { useStoreSelector } from "@/state/store-select";

type Switch = NonNullable<Message["modelSwitch"]>;

/** Where another model took over, by the place of the item its turn starts at: the person's message, else its first row. */
export function modelSwitches(items: readonly TranscriptItem[]): ReadonlyMap<number, Switch> {
  const found = new Map<number, Switch>();
  const rowsOf = (item: TranscriptItem) => item.kind === "message" ? [item.message] : item.messages;
  items.forEach((item, place) => {
    for (const reply of rowsOf(item)) {
      if (!reply.modelSwitch) continue;
      let at = reply.turnId === undefined ? place : items.findIndex((one) => rowsOf(one).some((row) => row.turnId === reply.turnId));
      while (at > 0 && rowsOf(items[at - 1]!).every((row) => row.role === "user")) at -= 1;
      found.set(at, reply.modelSwitch);
    }
  });
  return found;
}

function ModelSwitchRow({ from, to }: Switch) {
  const instances = useStoreSelector((state) => state.instances);
  const [before, after] = [from, to].map((ran) => modelLabel(instances.find((one) => one.instanceId === ran.instanceId), ran.model));
  return (
    <div role="note" aria-label={t("chat.modelSwitchAria", { from: before!, to: after! })} data-model-switch="" className="flex items-center gap-3 py-1 text-[12px] leading-4 text-ink-tertiary">
      <span aria-hidden="true" className="h-px min-w-3 flex-1 bg-hairline" />
      <span className="flex min-w-0 flex-wrap items-center justify-center gap-x-1.5 text-center">
        <span>{t("chat.modelSwitch")}</span>
        <bdi className="text-ink-secondary [overflow-wrap:anywhere]">{before}</bdi>
        <ArrowRight size={12} aria-hidden="true" className="shrink-0 rtl:-scale-x-100" />
        <bdi className="text-ink-secondary [overflow-wrap:anywhere]">{after}</bdi>
      </span>
      <span aria-hidden="true" className="h-px min-w-3 flex-1 bg-hairline" />
    </div>
  );
}

export function withModelSwitch(change: Switch | undefined, divider: ReactNode): ReactNode {
  return change ? <><ModelSwitchRow {...change} />{divider}</> : divider;
}
