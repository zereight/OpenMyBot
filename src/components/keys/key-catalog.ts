import { AudioLines, Blocks, CalendarClock, Fingerprint, Image, LockKeyhole, Phone, Search, Server, Zap, type LucideIcon } from "lucide-react";
import { BoatMark } from "../BoatMark";
import type { AppSettingsSection, ConfigStatus } from "@/state/store";
import type { SavedKey } from "@/state/config-status";
import type { KeyProvider } from "@/lib/analytics-allowlist";
import { t } from "@/lib/i18n";
import type { LocaleKey } from "@/locales";
import type { ProviderIconPreset } from "../../../shared/provider-icon";
import { MODELGO_URL } from "../../../shared/modelgo";

export type KeySectionId = "voice" | "computers" | "apps" | "helpers";

export const KEY_SECTIONS: ReadonlyArray<{ id: KeySectionId; titleKey: LocaleKey; purposeKey: LocaleKey }> = [
  { id: "voice", titleKey: "keys.section.voice", purposeKey: "keys.section.voice.purpose" },
  { id: "computers", titleKey: "keys.section.computers", purposeKey: "keys.section.computers.purpose" },
  { id: "apps", titleKey: "keys.section.apps", purposeKey: "keys.section.apps.purpose" },
  { id: "helpers", titleKey: "keys.section.helpers", purposeKey: "keys.section.helpers.purpose" },
];

export type TestableProvider = "openai" | "openrouter" | "xai" | "modelgo" | "treg";

export type DesktopSlot = Parameters<NonNullable<NonNullable<Window["ogb"]>["setCredential"]>>[0];
export type DesktopSlotOptions = NonNullable<Parameters<NonNullable<NonNullable<Window["ogb"]>["setCredential"]>>[2]>;

/** `idle`: the key is saved but nothing uses it yet, so the row says Saved, never Connected. */
export interface SavedState { configured: boolean; last4?: string; included?: boolean; idle?: boolean }

export interface KeyTarget {
  patch: (value: string, firstKey: boolean) => Record<string, unknown>;
  slot?: DesktopSlot;
  storeOptions?: (value: string, firstKey: boolean) => DesktopSlotOptions | undefined;
  saved: (config: ConfigStatus) => SavedState;
  placeholder: string;
  placeholderKey?: LocaleKey;
  href?: string;
  test?: TestableProvider;
  /** The address the check sends the key to, when it is set beside the key: a new address checks the saved key again. */
  testAt?: (config: ConfigStatus) => string | undefined;
  verifiedOnSave?: boolean;
  analytics: KeyProvider;
  shape?: RegExp;
  warningKey?: LocaleKey;
  noteKey?: LocaleKey;
}

export type KeyId =
  | "openai" | "xai" | "openrouter" | "modelgo" | "deepseek" | "liveCalls" | "liveKey" | "elevenlabs" | "fishAudio" | "geminiTts" | "cartesiaTts" | "chatterbox" | "box" | "vps" | "onePassword" | "composio" | "treg" | "postiz"
  | "jev" | "openrouterHelper" | "workersAi" | "customDecider" | "imageOpenai" | "imageGemini" | "imageCustom";

export type KeyMark = { driverKind: string; preset?: ProviderIconPreset } | { icon: LucideIcon | typeof BoatMark };

export interface KeyEntry {
  id: KeyId;
  section: KeySectionId;
  labelKey: LocaleKey;
  purposeKey: LocaleKey;
  name: string;
  env: readonly string[];
  words: readonly string[];
  mark: KeyMark;
  kind: "key" | "uses" | "panel" | "elsewhere";
  target?: KeyTarget;
  uses?: KeyId;
  opens?: AppSettingsSection;
  whereKey?: LocaleKey;
  status?: (config: ConfigStatus) => SavedState;
}

function flag(saved: SavedKey | undefined): SavedState {
  return { configured: saved?.configured === true, ...(saved?.configured && saved.last4 ? { last4: saved.last4 } : {}) };
}

type TopLevelKey = "openai" | "openrouter" | "xai" | "modelgo" | "deepseek" | "treg";

function providerKey(name: TopLevelKey, rest: Omit<KeyTarget, "patch" | "saved">): KeyTarget {
  return { patch: (value) => ({ [name]: { key: value } }), saved: (config) => flag(config[name]), ...rest };
}

const OPENAI_SHAPE = /^sk-(proj|svcacct|admin)-/;
const provider = (driverKind: string, preset?: ProviderIconPreset): KeyMark => ({ driverKind, ...(preset ? { preset } : {}) });

export const KEY_CATALOG: readonly KeyEntry[] = [
  { id: "openai", section: "voice", labelKey: "keys.openai.label", purposeKey: "keys.purpose.openaiVoice", name: "OpenAI", env: ["OMB_OPENAI_API_KEY"],
    words: ["openai", "chatgpt", "gpt", "live calls"], mark: provider("openai-compat", "openai"), kind: "key",
    target: providerKey("openai", { slot: "openaiApiKey", placeholder: "sk-…", href: "https://platform.openai.com/api-keys", test: "openai", analytics: "openai", shape: OPENAI_SHAPE }) },
  { id: "liveCalls", section: "voice", labelKey: "call.live.key", purposeKey: "keys.purpose.liveCalls", name: "OpenAI", env: [],
    words: ["openai", "live calls", "calls", "voice", "talk", "gpt-live", "read aloud", "speech", "tts"], mark: { icon: Phone }, kind: "uses", uses: "openai" },
  { id: "liveKey", section: "voice", labelKey: "keys.label.liveKey", purposeKey: "keys.purpose.liveKey", name: "OpenAI", env: ["OMB_OPENAI_LIVE_KEY"],
    words: ["openai", "live calls", "calls", "voice", "gpt-live", "azure", "foundry"], mark: { icon: Phone }, kind: "key",
    target: { patch: (value) => ({ live: { key: value } }), slot: "openaiLiveKey",
      saved: (config) => flag(config.savedKeys?.openaiLiveKey ?? { configured: config.live?.keySource === "live" }),
      placeholder: "sk-…", href: "https://platform.openai.com/api-keys", analytics: "openai_live", shape: OPENAI_SHAPE } },
  { id: "elevenlabs", section: "voice", labelKey: "keys.label.elevenlabs", purposeKey: "keys.purpose.elevenlabs", name: "ElevenLabs", env: ["OMB_TTS_KEY"],
    words: ["elevenlabs", "eleven labs", "voice", "voices", "speech", "tts"], mark: { icon: AudioLines }, kind: "key",
    target: { patch: (value) => ({ tts: { key: value } }), slot: "ttsKey", verifiedOnSave: true,
      saved: (config) => ({ ...flag(config.savedKeys?.ttsKey ?? { configured: config.tts?.provider === "elevenlabs" && config.tts.configured && !config.tts.included }),
        ...(config.tts?.included ? { included: true } : {}) }),
      placeholder: "sk_…", href: "https://elevenlabs.io/app/settings/api-keys", analytics: "elevenlabs", shape: /^sk_/ } },
  { id: "geminiTts", section: "voice", labelKey: "keys.label.gemini", purposeKey: "keys.purpose.gemini", name: "Gemini", env: ["OMB_GEMINI_API_KEY"],
    words: ["google", "gemini", "google ai studio", "speech", "voice", "tts", "image", "images", "pictures", "video", "clips"], mark: { icon: AudioLines }, kind: "key",
    target: { patch: (value) => ({ tts: { geminiKey: value } }), slot: "geminiTtsKey",
      saved: (config) => flag(config.savedKeys?.geminiTtsKey), placeholderKey: "voice.gemini.keyPlaceholder", placeholder: "...",
      href: "https://aistudio.google.com/api-keys", analytics: "gemini_tts" } },
  { id: "fishAudio", section: "voice", labelKey: "keys.label.fishAudio", purposeKey: "keys.purpose.fishAudio", name: "Fish Audio", env: ["OMB_FISH_AUDIO_API_KEY"],
    words: ["fish", "fish audio", "voice", "voices", "speech", "tts"], mark: { icon: AudioLines }, kind: "key",
    target: { patch: (value) => ({ tts: { fishKey: value } }), slot: "fishAudioKey", verifiedOnSave: true,
      saved: (config) => flag(config.savedKeys?.fishAudioKey ?? { configured: config.tts?.provider === "fish" && config.tts.configured }),
      placeholder: "…", placeholderKey: "voice.fish.keyPlaceholder", href: "https://fish.audio/app/api-keys/", analytics: "fish_audio" } },
  { id: "cartesiaTts", section: "voice", labelKey: "keys.label.cartesiaTts", purposeKey: "keys.purpose.cartesiaTts", name: "Cartesia", env: ["OMB_CARTESIA_API_KEY"],
    words: ["cartesia", "sonic", "voice", "voices", "speech", "tts"], mark: { icon: AudioLines }, kind: "key",
    target: { patch: (value) => ({ tts: { cartesiaKey: value } }), slot: "cartesiaTtsKey", verifiedOnSave: true,
      saved: (config) => flag(config.savedKeys?.cartesiaTtsKey), placeholder: "…", placeholderKey: "voice.cartesia.keyPlaceholder",
      href: "https://play.cartesia.ai/keys", analytics: "cartesia_tts" } },
  { id: "chatterbox", section: "voice", labelKey: "voice.chatterboxServer", purposeKey: "voice.chatterboxHelp", name: "Chatterbox", env: [],
    words: ["chatterbox", "voice", "tts", "speech", "base url", "server", "address", "local"], mark: { icon: AudioLines }, kind: "panel",
    status: (config) => ({ configured: Boolean(config.tts?.baseUrl?.trim()) }) },
  { id: "xai", section: "voice", labelKey: "keys.xai.label", purposeKey: "keys.purpose.xaiMedia", name: "xAI", env: ["XAI_API_KEY"],
    words: ["xai", "grok", "pictures", "images"], mark: provider("grok", "xai"), kind: "key",
    target: providerKey("xai", { slot: "xaiApiKey", placeholder: "xai-…", href: "https://console.x.ai", test: "xai", analytics: "xai", shape: /^xai-/ }) },
  { id: "deepseek", section: "voice", labelKey: "keys.deepseek.label", purposeKey: "keys.purpose.deepseekVoice", name: "DeepSeek", env: ["OMB_DEEPSEEK_API_KEY"],
    words: ["deepseek", "dsh", "harness", "voice", "speech", "dictation"], mark: provider("deepseekAgent", "deepseek"), kind: "key",
    target: providerKey("deepseek", { slot: "deepseekApiKey", placeholder: "sk-…", href: "https://platform.deepseek.com/api_keys", analytics: "deepseek" }) },
  { id: "box", section: "computers", labelKey: "keys.boat.label", purposeKey: "keys.purpose.box", name: "boat.dev", env: ["BOX_TOKEN", "OMB_BOAT_SIGN_IN"],
    words: ["boat", "box", "cloud desktop", "cloud computer", "computer", "sandbox", "sign in"], mark: { icon: BoatMark }, kind: "key",
    target: { patch: (value) => ({ box: { token: value } }), slot: "boxToken", verifiedOnSave: true,
      // The row's field is the pasted key's: a "Sign in with Boat" connection alone is not a saved key.
      saved: (config) => ({ ...flag(config.box?.included || config.box?.keySaved === false ? undefined : config.box), ...(config.box?.included ? { included: true } : {}) }),
      placeholder: "boat_…", href: "https://docs.boat.dev/api-keys", analytics: "boat", shape: /^(boat|box)_/, warningKey: "keys.boat.warning" } },
  { id: "vps", section: "computers", labelKey: "keys.vps.ownServer", purposeKey: "keys.purpose.vps", name: "VPS", env: [],
    words: ["vps", "ssh", "server", "self-hosted", "computer", "docker"], mark: { icon: Server }, kind: "panel",
    status: (config) => ({ configured: config.vps?.configured === true }) },
  { id: "onePassword", section: "computers", labelKey: "settings.logins.onePassword.title", purposeKey: "keys.purpose.onePassword", name: "1Password", env: [],
    words: ["1password", "one password", "logins", "passwords", "vault", "service account"], mark: { icon: LockKeyhole }, kind: "elsewhere",
    opens: "logins", whereKey: "keys.where.vault" },
  { id: "composio", section: "apps", labelKey: "keys.composio.keyLabel", purposeKey: "keys.purpose.composioKey", name: "Composio", env: ["COMPOSIO_API_KEY"],
    words: ["composio", "connected apps", "apps", "gmail", "slack", "github", "notion", "self-host", "personal key", "for you", "uak"], mark: { icon: Blocks }, kind: "key",
    target: { patch: (value) => ({ composio: { apiKey: value } }), slot: "composioApiKey", verifiedOnSave: true,
      saved: (config) => config.composio?.personal ? { configured: true, ...(config.composio.last4 ? { last4: config.composio.last4 } : {}), ...(config.composio.personal.held || config.composio.personal.choose ? { idle: true } : {}) } : ({ ...flag((config.composio?.mode ?? "self-hosted") === "self-hosted" ? config.composio : undefined),
        ...(config.composio?.mode === "managed" ? { included: true } : {}) }),
      placeholder: "ak_… / uak_…", href: "https://dashboard.composio.dev/~/project/settings/api-keys", analytics: "composio", shape: /^u?ak_/, noteKey: "keys.composio.note" } },
  { id: "treg", section: "apps", labelKey: "keys.treg.label", purposeKey: "keys.purpose.treg", name: "treg", env: ["OMB_TREG_KEY"],
    words: ["treg", "research", "x", "twitter", "companies", "people", "funding", "news"], mark: { icon: Search }, kind: "key",
    target: { ...providerKey("treg", { slot: "tregApiKey", placeholder: "…", placeholderKey: "keys.treg.placeholder", href: "https://treg.to", test: "treg", analytics: "treg" }),
      saved: (config) => ({ ...flag(config.treg), ...(config.xResearch?.included && !config.treg?.configured ? { included: true } : {}) }) } },
  { id: "postiz", section: "apps", labelKey: "keys.postiz.label", purposeKey: "keys.purpose.postiz", name: "Postiz", env: ["OMB_POSTIZ_API_KEY"],
    words: ["postiz", "social", "social media", "posts", "schedule", "linkedin", "instagram", "x", "twitter"], mark: { icon: CalendarClock }, kind: "key",
    target: { patch: (value) => ({ postiz: { key: value } }), slot: "postizApiKey", verifiedOnSave: true, saved: (config) => flag(config.postiz),
      placeholder: "…", placeholderKey: "keys.postiz.placeholder", href: "https://platform.postiz.com/settings", analytics: "postiz" } },
  { id: "openrouter", section: "helpers", labelKey: "keys.openrouter.label", purposeKey: "keys.purpose.openrouterMedia", name: "OpenRouter", env: ["OMB_OPENROUTER_API_KEY"],
    words: ["openrouter", "router", "models"], mark: provider("openai-compat", "openrouter"), kind: "key",
    target: providerKey("openrouter", { slot: "openrouterApiKey", placeholder: "sk-or-v1-…", href: "https://openrouter.ai/keys", test: "openrouter", analytics: "openrouter", shape: /^sk-or-/ }) },
  { id: "modelgo", section: "helpers", labelKey: "keys.modelgo.label", purposeKey: "keys.purpose.modelgoMedia", name: "ModelGo", env: ["OMB_MODELGO_API_KEY"],
    words: ["modelgo", "model go", "one key", "sponsor"], mark: provider("modelgo"), kind: "key",
    target: providerKey("modelgo", { slot: "modelgoApiKey", placeholder: "…", placeholderKey: "keys.modelgo.placeholder", href: MODELGO_URL, test: "modelgo", analytics: "modelgo", noteKey: "keys.modelgo.note" }) },
  { id: "jev", section: "helpers", labelKey: "decider.key.label", purposeKey: "keys.purpose.jev", name: "Jev", env: ["OMB_JEV_API_KEY"],
    words: ["jev", "typesafe", "decisions", "extraction", "helper", "rooms"], mark: { icon: Zap }, kind: "key",
    target: { patch: (value) => ({ decider: { key: value } }), slot: "jevApiKey", verifiedOnSave: true,
      saved: (config) => ({ ...flag(config.savedKeys?.jevApiKey ?? { configured: config.helpers?.own.jev === true }), ...(config.decider?.included ? { included: true } : {}) }),
      placeholder: "…", placeholderKey: "decider.key.placeholder", href: "https://typesafe.ai", analytics: "jev" } },
  { id: "openrouterHelper", section: "helpers", labelKey: "keys.label.openrouterHelper", purposeKey: "keys.purpose.openrouterHelper", name: "OpenRouter", env: ["OMB_OPENROUTER_DECIDER_KEY"],
    words: ["openrouter", "decisions", "helper"], mark: provider("openai-compat", "openrouter"), kind: "key",
    target: { patch: (value) => ({ decider: { openrouterKey: value } }), slot: "openrouterDeciderKey", verifiedOnSave: true,
      saved: (config) => flag(config.savedKeys?.openrouterDeciderKey ?? { configured: config.helpers?.own.openrouter === true }),
      placeholder: "sk-or-v1-…", href: "https://openrouter.ai/keys", analytics: "openrouter_decider", shape: /^sk-or-/ } },
  { id: "workersAi", section: "helpers", labelKey: "decider.workersAi.title", purposeKey: "keys.purpose.workersAi", name: "Cloudflare", env: ["OMB_WORKERS_AI_TOKEN"],
    words: ["cloudflare", "workers ai", "clef", "clairic", "decisions", "helper"], mark: { icon: Zap }, kind: "elsewhere",
    opens: "decisionModel", whereKey: "keys.where.decisions",
    status: (config) => flag(config.savedKeys?.workersAiToken ?? { configured: config.helpers?.own.workersAi === true }) },
  { id: "customDecider", section: "helpers", labelKey: "decider.custom.key.label", purposeKey: "keys.purpose.customDecider", name: "Custom endpoint", env: ["OMB_CUSTOM_DECIDER_KEY"],
    words: ["custom", "endpoint", "gateway", "system one", "decisions", "helper"], mark: { icon: Zap }, kind: "elsewhere",
    opens: "decisionModel", whereKey: "keys.where.decisions",
    status: (config) => flag(config.savedKeys?.customDeciderKey ?? { configured: false }) },
  { id: "imageOpenai", section: "helpers", labelKey: "keys.label.imageOpenai", purposeKey: "keys.purpose.imageOpenai", name: "OpenAI", env: ["OMB_OPENAI_IMAGE_KEY"],
    words: ["openai", "image", "images", "pictures", "avatar", "gpt image"], mark: { icon: Image }, kind: "key",
    target: { patch: (value) => ({ imageGen: { key: value } }), slot: "openaiImageApiKey",
      saved: (config) => flag(config.savedKeys?.openaiImageApiKey ?? { configured: config.imageGen?.openaiConfigured === true }),
      placeholder: "sk-…", href: "https://platform.openai.com/api-keys", analytics: "openai_image", shape: OPENAI_SHAPE } },
  { id: "imageGemini", section: "helpers", labelKey: "keys.label.imageGemini", purposeKey: "keys.purpose.imageGemini", name: "Gemini", env: ["OMB_GEMINI_IMAGE_KEY"],
    words: ["gemini", "google", "nano banana", "image", "images", "pictures"], mark: { icon: Image }, kind: "elsewhere",
    opens: "imageGeneration", whereKey: "keys.where.imageGeneration",
    status: (config) => flag(config.savedKeys?.geminiImageApiKey ?? { configured: config.imageGen?.geminiConfigured === true }) },
  { id: "imageCustom", section: "helpers", labelKey: "keys.label.imageCustom", purposeKey: "keys.purpose.imageCustom", name: "Custom", env: ["OMB_CUSTOM_IMAGE_KEY"],
    words: ["image", "images", "pictures", "avatar", "custom"], mark: { icon: Fingerprint }, kind: "elsewhere",
    opens: "imageGeneration", whereKey: "keys.where.imageGeneration",
    status: (config) => flag(config.savedKeys?.customImageApiKey ?? { configured: config.imageGen?.customKeyConfigured === true }) },
];

export function keyEntry(id: KeyId): KeyEntry {
  const entry = KEY_CATALOG.find((candidate) => candidate.id === id);
  if (!entry) throw new Error(`no key ${id}`);
  return entry;
}

/** With Azure OpenAI, a custom endpoint, Fish Audio, Gemini or ElevenLabs chosen for Live calls, the row for their key is about that service:
 * required, and no OpenAI key. With Fish Audio, Gemini or ElevenLabs it is that service's key itself, which its voices use too. */
export function shownKeyEntry(id: KeyId, config: ConfigStatus | null | undefined): KeyEntry {
  const entry = keyEntry(id);
  const provider = config?.live?.provider;
  if (id !== "liveKey" || (provider !== "azure" && provider !== "custom" && provider !== "fish" && provider !== "gemini" && provider !== "elevenlabs") || !entry.target) return entry;
  const { shape: _openAiShape, ...target } = entry.target;
  if (provider === "fish") {
    return { ...entry, name: "Fish Audio", labelKey: "keys.label.fishAudio", purposeKey: "keys.purpose.liveKeyFish", target: keyEntry("fishAudio").target };
  }
  if (provider === "gemini") {
    return { ...entry, name: "Gemini", labelKey: "keys.label.gemini", purposeKey: "keys.purpose.liveKeyGemini", target: keyEntry("geminiTts").target };
  }
  if (provider === "elevenlabs") {
    // Cloud's included voices cannot place Live calls, so this row asks for the person's own key even then.
    const voices = keyEntry("elevenlabs").target!;
    const saved = (config: ConfigStatus): SavedState => {
      const { included: _included, ...own } = voices.saved(config);
      return own;
    };
    return { ...entry, name: "ElevenLabs", labelKey: "keys.label.elevenlabs", purposeKey: "keys.purpose.liveKeyElevenLabs", target: { ...voices, saved } };
  }
  if (provider === "custom") {
    const { href: _openAiPage, ...own } = target;
    return { ...entry, name: "Custom endpoint", labelKey: "call.live.customKeyField", purposeKey: "keys.purpose.liveKeyCustom", target: { ...own, placeholder: "…" } };
  }
  return { ...entry, name: "Azure OpenAI", labelKey: "call.live.azureKeyField", purposeKey: "keys.purpose.liveKeyAzure", target: { ...target, placeholder: "…", href: "https://portal.azure.com" } };
}

export function keySection(entry: KeyEntry) {
  return KEY_SECTIONS.find((section) => section.id === entry.section)!;
}

export function savedState(entry: KeyEntry, config: ConfigStatus | null | undefined): SavedState {
  if (!config) return { configured: false };
  if (entry.uses) return savedState(keyEntry(entry.uses), config);
  return entry.target?.saved(config) ?? entry.status?.(config) ?? { configured: false };
}

/** With Azure, a custom endpoint, Fish Audio, Gemini or ElevenLabs chosen, Live calls do not use the OpenAI key the Live calls row points at, so that row is
 * hidden. */
export function keyHidden(id: KeyId, config: ConfigStatus | null | undefined): boolean {
  // Pictures use the provider's connection, so a key for pictures alone is not asked for: its row shows only while one is saved.
  if (id === "imageOpenai") return (config?.savedKeys?.openaiImageApiKey?.configured ?? config?.imageGen?.openaiConfigured) !== true;
  if (id === "imageGemini") return (config?.savedKeys?.geminiImageApiKey?.configured ?? config?.imageGen?.geminiConfigured) !== true;
  const provider = config?.live?.provider;
  return id === "liveCalls" && (provider === "azure" || provider === "custom" || provider === "fish" || provider === "gemini" || provider === "elevenlabs");
}

/** With `config`, the row is matched as shown: the Live key row by the provider Live calls use. */
export function keyMatches(entry: KeyEntry, query: string, config?: ConfigStatus | null): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const shown = config ? shownKeyEntry(entry.id, config) : entry;
  return [t(shown.labelKey), t(shown.purposeKey), t(keySection(shown).titleKey), shown.name, ...shown.words].some((part) => part.toLowerCase().includes(q));
}

export function looksLikeOtherKey(entry: KeyEntry, value: string): KeyEntry | null {
  const key = value.trim();
  const own = entry.uses ? keyEntry(entry.uses) : entry;
  if (!key || own.target?.shape?.test(key)) return null;
  return KEY_CATALOG.find((other) => other.name !== own.name && other.target?.shape?.test(key)) ?? null;
}
