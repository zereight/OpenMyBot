import { Ban, Check, Hand, RefreshCw, Workflow, type LucideIcon } from "lucide-react";
import { useCallback, useEffect, useId, useState, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import { t } from "@/lib/i18n";
import { showBesidePanel } from "@/lib/page-open";
import { whenLabel } from "@/lib/schedule-label";
import { SIDEBAR_INLINE, useMediaQuery } from "@/lib/use-media-query";
import { wayLanes } from "@/lib/way-lanes";
import { api } from "@/state/api";
import { isNewChatThread } from "@/state/new-chat";
import type { Bot } from "@/state/store";
import { useStoreActions } from "@/state/store-select";
import { BesidePanel } from "./BesidePanel";
import { NavRow } from "./bot-panel/rows";
import { SettingPopup } from "./bot-panel/SettingPopup";

type WayRuleKind = "always" | "never" | "ask";

const LANE_WIDTH = 14;
const ARRIVES_Y = 9;
const LEAVES_Y = 17;

const RULES: Record<WayRuleKind, { icon: LucideIcon; tone: string }> = {
  always: { icon: Check, tone: "text-success" },
  never: { icon: Ban, tone: "text-danger" },
  ask: { icon: Hand, tone: "text-warning" },
};

interface Sourcing { /** The file a line comes from; empty for the instructions. */ file: string; text: string }

export interface WayOfWorking {
  who: string;
  steps: { text: string; source: Sourcing }[];
  /** `from` and `to` are places in `steps`; `to` is null where the work ends. */
  jumps: { from: number; to: number | null; text: string; source: Sourcing }[];
  rules: { kind: WayRuleKind; text: string; source: Sourcing }[];
  /** The place in `steps` the conversation had reached. */
  at: number | null;
}

/** The last drawing, which the server keeps. */
export interface KeptWay {
  way: WayOfWorking | null;
  /** The conversation `way.at` is about. */
  threadId?: string | null;
  drawnAt?: number;
  /** What it was drawn from is different by now. */
  changed?: boolean;
  drawing: boolean;
  failed: boolean;
}

const LOOK_AGAIN_MS = 2_000;

/** Opens beside the chat; over the page where there is no room for that. */
export function BotWayRow({ bot }: { bot: Bot }) {
  const { dispatch } = useStoreActions();
  const fits = useMediaQuery(SIDEBAR_INLINE, false);
  const [open, setOpen] = useState(false);
  return (
    <>
      <NavRow data-panel-row="way" icon={Workflow} title={t("botWay.title")} onClick={() => (fits ? showBesidePanel("way", dispatch) : setOpen(true))} />
      {open && !fits && <SettingPopup data-setting-popup="way" title={t("botWay.title")} grows onClose={() => setOpen(false)}><BotWay bot={bot} /></SettingPopup>}
    </>
  );
}

export function BotWayPanel({ bot }: { bot: Bot }) {
  return (
    <BesidePanel title={t("botWay.title")} note={bot.name} closeLabel={t("botWay.close")} data-way-panel="">
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 pb-3"><BotWay key={bot.id} bot={bot} /></div>
    </BesidePanel>
  );
}

/** A bot's way of working, drawn from its instructions when asked. The server draws and keeps it, so it can be closed
 * meanwhile. */
export function BotWay({ bot }: { bot: Bot }) {
  const { flushBotPatches } = useStoreActions();
  const [kept, setKept] = useState<KeptWay | null>(null);
  const [unreachable, setUnreachable] = useState(false);
  const soul = bot.soul ?? "", path = `/api/bots/${bot.id}/way-of-working`;
  const threadId = isNewChatThread(bot.threadId) ? null : bot.threadId;
  const drawing = kept?.drawing === true;
  const ask = useCallback(async (request: () => Promise<KeptWay>) => {
    try {
      setKept(await request());
      setUnreachable(false);
    } catch {
      setUnreachable(true);
    }
  }, []);
  useEffect(() => { void ask(() => api<KeptWay>(path)); }, [ask, path, soul]);
  useEffect(() => {
    if (!drawing) return;
    const timer = setInterval(() => void ask(() => api<KeptWay>(path)), LOOK_AGAIN_MS);
    return () => clearInterval(timer);
  }, [ask, path, drawing]);
  const way = kept?.way ?? null;
  if (!soul.trim() && !way) return <p className="px-1 text-[13px] leading-[18px] text-ink-secondary">{t("botWay.noInstructions", { name: bot.name })}</p>;
  const draw = () => ask(async () => {
    await flushBotPatches(bot.id);
    return api<KeptWay>(path, { method: "POST", body: JSON.stringify(threadId ? { threadId } : {}) });
  });
  const drawnAt = way && kept?.drawnAt ? t(kept.changed ? "botWay.changed" : "botWay.asOf", { time: whenLabel(kept.drawnAt) }) : "";
  const status = drawing ? t("botWay.reading")
    : unreachable || kept?.failed ? <><span className="text-danger">{t("botWay.failed")}</span> {drawnAt}</>
    : drawnAt || t("botWay.hint");
  return (
    <div data-bot-way="" className="flex flex-col gap-3 text-[13px] leading-[18px]">
      <div className="flex items-center gap-3 px-1">
        <div className="grid min-w-0 flex-1 items-center text-ink-secondary [&>*]:[grid-area:1/1]">
          <p aria-hidden="true" className="invisible">{t("botWay.reading")}</p>
          <p aria-live="polite">{kept || unreachable ? status : null}</p>
        </div>
        <button type="button" className="ui-button ui-button-sm shrink-0" disabled={drawing || !soul.trim()} aria-busy={drawing} onClick={() => void draw()}>
          <RefreshCw size={14} aria-hidden="true" className={cn(drawing && "animate-spin motion-reduce:animate-none")} />
          {t(way ? "botWay.redraw" : "botWay.draw")}
        </button>
      </div>
      {way && <Way way={way} here={kept?.threadId === threadId} />}
    </div>
  );
}

function Way({ way, here }: { way: WayOfWorking; here: boolean }) {
  return (
    <>
      {way.who && <p dir="auto" className="px-1 text-[14px] font-medium leading-5 text-ink [overflow-wrap:anywhere]">{way.who}</p>}
      <section className="rounded-xl bg-card px-3 py-2.5">
        <h4 className="pb-2 font-medium text-ink-secondary">{t("botWay.steps")}</h4>
        {way.steps.length > 0 ? <Steps way={way} at={here ? way.at : null} /> : <p className="text-ink-secondary">{t("botWay.noSteps")}</p>}
      </section>
      {(Object.keys(RULES) as WayRuleKind[]).map((kind) => {
        const rules = way.rules.filter((rule) => rule.kind === kind);
        if (rules.length === 0) return null;
        const { icon: Icon, tone } = RULES[kind];
        return (
          <section key={kind} data-way-rules={kind} className="rounded-xl bg-card px-3 py-2.5">
            <h4 className="flex items-center gap-1.5 pb-1 font-medium text-ink-secondary"><Icon size={14} aria-hidden="true" className={tone} />{t(`botWay.${kind}`)}</h4>
            <ul>{rules.map((rule, index) => <li key={index}><Sourced source={rule.source}>{rule.text}</Sourced></li>)}</ul>
          </section>
        );
      })}
    </>
  );
}

function Steps({ way: { steps, jumps }, at }: { way: WayOfWorking; at: number | null }) {
  const arcs = jumps.flatMap(({ from, to }) => (to === null ? [] : [{ from, to }]));
  const lanes = wayLanes(arcs);
  const laneCount = arcs.length ? Math.max(...lanes) + 1 : 0;
  return (
    <ol className="grid" style={{ gridTemplateColumns: `minmax(0, 1fr) ${laneCount * LANE_WIDTH + (laneCount ? 6 : 0)}px` }}>
      {steps.map((step, index) => {
        const current = index === at;
        return (
          <li key={index} data-way-step={index + 1} aria-current={current ? "step" : undefined} style={{ gridRow: index + 1, gridColumn: 1 }} className="flex min-w-0 gap-2">
            <span aria-hidden="true" className="flex flex-col items-center">
              <span className={cn("flex size-6 shrink-0 items-center justify-center rounded-full text-[12px] font-medium tabular-nums", current ? "bg-accent text-accent-ink" : "bg-ink/[0.08] text-ink")}>{index + 1}</span>
              {index < steps.length - 1 && <span className="my-0.5 min-h-3 w-px flex-1 bg-ink/20" />}
            </span>
            <div className={cn("min-w-0 flex-1", index < steps.length - 1 && "pb-2.5")}>
              <Sourced source={step.source} strong={current}>
                {step.text}
                {current && <span className="ms-2 inline-block rounded-full bg-accent/15 px-2 text-[12px] font-medium leading-[18px] text-accent-text">{t("botWay.reached")}</span>}
              </Sourced>
              {jumps.filter((jump) => jump.from === index).map((jump, key) => (
                <Sourced key={key} source={jump.source} quiet>{jump.to === null ? t("botWay.stop", { when: jump.text }) : t("botWay.jump", { when: jump.text, step: jump.to + 1 })}</Sourced>
              ))}
            </div>
          </li>
        );
      })}
      {arcs.map(({ from, to }, index) => {
        const lane = lanes[index]!, up = to < from;
        return (
          <li key={`jump:${index}`} aria-hidden="true" data-way-jump={`${from + 1}-${to + 1}`} className="pointer-events-none relative rounded-e-lg border-y border-e border-ink/35"
            style={{ gridRow: `${Math.min(from, to) + 1} / ${Math.max(from, to) + 1}`, gridColumn: 2, marginTop: up ? ARRIVES_Y : LEAVES_Y, marginBottom: up ? -LEAVES_Y : -ARRIVES_Y, marginInlineStart: 4, width: (lane + 1) * LANE_WIDTH - 2 }}>
            <span className={cn("absolute start-0 size-[7px] rotate-45 border-b border-s border-ink/60 rtl:-rotate-45", up ? "-top-[4px]" : "-bottom-[4px]")} />
          </li>
        );
      })}
    </ol>
  );
}

function Sourced({ source, strong = false, quiet = false, children }: { source: Sourcing; strong?: boolean; quiet?: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const id = useId();
  return (
    <>
      <button type="button" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)} dir="auto"
        className={cn("-mx-1.5 block w-[calc(100%+12px)] rounded-md px-1.5 py-[3px] text-start [overflow-wrap:anywhere] transition-colors duration-[120ms] hover:bg-ink/[0.06] active:bg-ink/[0.08] motion-reduce:transition-none", quiet ? "text-[12px] leading-4 text-ink-secondary" : "text-ink", strong && "font-medium")}>
        {children}
      </button>
      <blockquote id={id} hidden={!open} dir="auto" aria-label={source.file || t("botWay.source")} className="my-1 rounded-md bg-ink/[0.05] px-2 py-1.5 text-[12px] leading-4 text-ink-secondary [overflow-wrap:anywhere]">
        {source.file && <span className="block font-medium">{source.file}</span>}
        {source.text}
      </blockquote>
    </>
  );
}
