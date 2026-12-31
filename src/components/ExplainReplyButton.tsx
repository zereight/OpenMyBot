import { useEffect } from "react";
import { Loader2, Square, Volume2 } from "lucide-react";

import { ACTION_ICON, messageActionClass } from "@/components/MessageActions";
import { cn } from "@/lib/cn";
import { activeLocale, t } from "@/lib/i18n";
import { deviceSpeaks } from "@/lib/local-voice";
import { speaker } from "@/lib/tts";
import { useSpeech } from "@/lib/tts/useSpeech";
import { api } from "@/state/api";
import { isLiveReply } from "@/state/live-reply";
import type { Message } from "@/state/store";
import { useStoreDispatch } from "@/state/store-select";
import { plainPreviewText } from "../../shared/plain-preview";

const KEPT_MAX = 50;
const kept = new Map<string, string>();
let explaining: { threadId: string; messageId: string } | null = null;

/** Whether this window can explain a bot's reply out loud. */
export function explainable(message: Message): boolean {
  return message.role === "bot" && message.kind === "text" && !isLiveReply(message) && deviceSpeaks() && window.ogb?.remoteClient?.active !== true;
}

/** An explanation stops with the chat it belongs to: its stop button is only there. */
export function useExplanationStops(threadId: string): void {
  useEffect(() => () => {
    if (explaining?.threadId === threadId && speaker.isSpeaking(explaining.messageId)) speaker.stop();
  }, [threadId]);
}

export function ExplainReplyButton({ botId, threadId, messageId }: { botId: string; threadId: string; messageId: string }) {
  const dispatch = useStoreDispatch();
  const speech = useSpeech();
  const mine = speech.messageId === messageId && speech.status !== "idle";
  const preparing = mine && speech.status === "preparing";
  const label = t(mine ? "chat.speak.stop" : "chat.explainAloud");
  const toggle = () => {
    if (speaker.isSpeaking(messageId)) return speaker.stop();
    const language = activeLocale();
    const key = `${threadId}:${messageId}:${language}`;
    explaining = { threadId, messageId };
    speaker.speakOnDevice(async (signal) => {
      const known = kept.get(key);
      if (known) return known;
      const { text } = await api<{ text: string }>("/api/explain-reply", { method: "POST", body: JSON.stringify({ botId, threadId, messageId, language }), signal });
      const plain = plainPreviewText(text);
      if (kept.size >= KEPT_MAX) kept.delete(kept.keys().next().value!);
      kept.set(key, plain);
      return plain;
    }, language, messageId).catch(() => dispatch({ type: "error", message: t("chat.explainAloudFailed") }));
  };
  return (
    <button type="button" onClick={toggle} aria-label={label} title={label} aria-busy={preparing} className={cn(messageActionClass, mine && "text-accent opacity-100")}>
      {preparing ? <Loader2 {...ACTION_ICON} className="animate-spin motion-reduce:animate-none" /> : mine ? <Square {...ACTION_ICON} className="fill-current" /> : <Volume2 {...ACTION_ICON} />}
    </button>
  );
}
