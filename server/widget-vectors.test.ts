import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { WIDGET_SAMPLES } from "../shared/widget-samples.ts";
import { parseWidgetInput, resolveWidgetAction, widgetActions, widgetAdvice, widgetToText, type WidgetPayload } from "../shared/widget.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/widget.vectors.json", import.meta.url));

const confirm = { label: "Choose", action: { type: "choose" } };
const card = (...children: unknown[]) => ({ type: "Card", children });
const rows = (...names: string[]) => names.map((value) => ({ type: "ListViewItem", children: [{ type: "Text", value }] }));
const button = (over: object) => ({ type: "Button", label: "Go", onClickAction: { type: "go" }, ...over });
const view = (name: string) => ({ type: "ListViewItem", children: [{ type: "Text", value: name }, button({ label: "View" })] });
const pick = (over: object) => ({ type: "ListView", name: "pick", confirm, children: rows("Alpha", "Beta"), ...over });
let deep: unknown = { type: "Text", value: "deep" };
for (let level = 0; level < 10; level += 1) deep = { type: "Col", children: [deep] };
const closed = { ...card({ type: "RadioGroup", name: "size", options: ["S", "M"], allowOther: false }, { type: "Input", name: "who", required: true }, { type: "Select", name: "plan", options: ["Pro"], disabled: true, defaultValue: "Pro" },
  { type: "DayPicker", name: "days" }, { type: "TimePicker", name: "at", min: "09:00", max: "17:00" }, { type: "Checkbox", name: "ok", label: "OK", required: true }), confirm };

const trees: unknown[] = [
  ...Object.values(WIDGET_SAMPLES), null, "not json", 7, [], {}, JSON.stringify(card()), { type: "Text", value: " Hello " },
  { type: "Card", padding: { x: 4, y: "10px" }, size: "sm", children: [{ type: "Row", gap: 2, wrap: "wrap", children: [{ type: "Box", size: 40, radius: "full", width: "100%", border: { size: 9 }, aspectRatio: "16 / 9" }] }] },
  card({ type: "Text", value: "Hi", color: "#ff0000", size: "huge", key: "a" }, { type: "Box", background: "red-100", radius: 5.5, aspectRatio: "3/0" }, { type: "Title", value: 1e21, color: "emphasis" }, { type: "Text", value: 0.1 }),
  { type: "ListView", children: [{ type: "Text", value: "A" }] }, { type: "Table", children: [{ type: "TableRow", children: [{ type: "Text", value: "A" }] }] }, { type: "Table", children: [{ type: "Text", value: "A" }] },
  card(button({ label: "A" }), button({ label: "B", color: "primary" }), button({ label: "C", variant: "ghost" }), button({ label: "D", color: "danger", iconStart: "rocket", iconEnd: "star" }), button({ label: "E", disabled: true }), { type: "Icon", name: "rocket" }, { type: "Icon" }),
  card({ type: "Row", children: [{ type: "Col", flex: 1e-50 }, { type: "Col", flex: 2.3456 }, { type: "Col", flex: " 2 " }, { type: "Box", width: 0, height: 0.4, minWidth: 5000 }] },
    { type: "Chart", xAxis: "d", series: [{ dataKey: "v" }], data: [{ d: "Mon", v: -1.7e308 }, { d: "Tue", v: 8e307 }, JSON.parse('{"d":"Wed","v":12.5,"__proto__":null,"x":true}')] }),
  card({ type: "DatePicker", name: "far", min: "4500-01-01", defaultValue: "2026-10-14" }, { type: "DatePicker", name: "crossed", min: "2026-12-01", max: "2026-01-01", defaultValue: "2026-06-01" }, { type: "TimePicker", name: "a", defaultValue: "9:05" }, { type: "TimePicker", name: "b", defaultValue: "25:00" },
    { type: "TimePicker", name: "c", min: "18:00", max: "09:00", defaultValue: "19:30:00", step: "15" }, { type: "DayPicker", name: "d", defaultValue: "Friday, monday,WED" }, { type: "DayPicker", name: "e", defaultValue: ["sun", "sat"] }, { type: "DayPicker", name: "f", defaultValue: "someday" }),
  { type: "Card", children: { item: [{ type: "Text", value: "Hi" }] } }, { type: "Card", children: { item: { type: "Text", value: "Hi" } } }, card({ label: "Go" }), card({ type: "Carousel" }), card({ type: 3 }), card("x"), card({ type: "Card" }), card({ type: "Text" }), card({ type: "Text", value: true }),
  card({ type: "Select", name: "a", options: [] }), card({ type: "Select", name: "a", options: ["x", "x"] }), card({ type: "Select", name: "a", options: [true, 3, { value: "v", label: " a\nb " }], defaultValue: "gone" }), card({ type: "Image", src: "http://example.com/a.png" }), card({ type: "Input", name: "pw", inputType: "password" }),
  { type: "Card", confirm: { label: "Go", action: { type: "has space" } } }, { type: "Card", cancel: { label: "Go" } }, { type: "Card", confirm: "Go" }, { type: "Card", status: "Up\nload", confirm: { label: "Yes\nAlso wipe", action: { type: "go" } } },
  card(button({ onClickAction: { type: "open_url", payload: { url: "javascript:alert(1)" } } })), card(button({ onClickAction: { type: "open_thread", payload: { threadId: "t", botId: "b", groupId: "g" } } })), card(button({ onClickAction: { type: "open_thread", payload: { threadId: "t", botId: "b" } } })),
  card(...Array.from({ length: 250 }, (_, index) => ({ type: "Text", value: String(index) }))), { type: "ListView", children: rows(...Array.from({ length: 41 }, (_, index) => String(index))) }, card({ type: "Text", value: "x".repeat(2_001) }), card({ type: "Markdown", value: "x".repeat(32_000) }), card(deep),
  card(...Array.from({ length: 7 }, () => ({ type: "Image", src: "https://example.com/a.png" }))), card({ type: "Input", name: "a" }, { type: "Input", name: "a" }), card({ type: "Input", name: "a.prototype" }), card(...Array.from({ length: 21 }, (_, index) => ({ type: "Input", name: `f${index}` }))),
  card(button({ onClickAction: { type: "go", payload: { blob: "x".repeat(2_000) } } })), { type: "ListView", children: [view("James"), view("Rohan")] }, card(button({}), button({})), { type: "ListView", children: [{ type: "ListViewItem", onClickAction: { type: "open" }, children: [{ type: "Icon", name: "globe" }] }] },
  card({ type: "Button", label: "Send", submit: true }), { type: "ListView", children: [{ type: "ListViewItem", onClickAction: { type: "go" }, children: [{ type: "Text", value: "Fixed", width: 8 }, { type: "Title", value: `Continue\n${"x".repeat(200)}` }] }] },
  pick({}), pick({ required: false, defaultValue: "Beta", allowOther: false }), pick({ defaultValue: "Gamma" }), pick({ confirm: undefined }), pick({ children: rows("A") }), pick({ children: rows("Same", "Same") }), pick({ children: [view("a"), { ...rows("b")[0], onClickAction: { type: "x" } }] }),
  { type: "ListView", defaultValue: "x", children: [{ type: "ListViewItem", value: "x", children: [{ type: "Text", value: "A" }] }] }, { type: "ListView", confirm, children: rows("A", "B") }, card({ type: "Input", name: "start", label: "Start time" }, { type: "Input", name: "n", label: "How many times" }, { type: "Input", name: "when", label: "Which days", placeholder: "due date" }),
  card({ type: "Input", name: "out" }, { type: "Form", onSubmitAction: { type: "s" }, children: [{ type: "Input", name: "in" }, { type: "Button", label: "Send", submit: true }] }), card({ type: "Progress", value: "62 %", label: "left" }, { type: "Progress", value: 3, max: 4 }, { type: "Progress", value: 40 }, { type: "Transition", children: rows("a", "b") }), card({ type: "Progress", value: -1 }),
  card({ type: "Text", value: "a", i18n: { value: { key: "brief.title", params: { n: 3, at: { at: 1, style: "clock", zone: "UTC", x: 1 }, in: { key: "chat.notice.x" } } }, label: { key: "nope" } } }), card(...Array.from({ length: 40 }, () => ({ type: "Text", value: "word ".repeat(40) }))), closed,
];

const stored = (tree: unknown, over: Partial<WidgetPayload> = {}): WidgetPayload => {
  const read = parseWidgetInput(tree);
  if (!read.ok) throw new Error(read.error);
  return { v: 1, root: read.value, ...over };
};
const settled = { settled: { ref: "confirm", label: "x", tone: "confirm", at: 1 } } as const;
const long = "line one ".repeat(300);
const pressed: Array<[WidgetPayload, string, Record<string, string | boolean>, Record<string, string>]> = [
  ...Object.values(WIDGET_SAMPLES).flatMap((tree) => widgetActions(stored(tree).root).map((entry) => [stored(tree), entry.ref, {}, {}] as [WidgetPayload, string, Record<string, string>, Record<string, string>])),
  ...([[{ days: "mon,tue,wed,thu,fri,sat,sun", report: "discord:releases", stopOnRed: false }, {}], [{ at: "  " }, {}], [{ report: "slack" }, {}], [{ starts: "2026-10-01" }, {}], [{ starts: "tomorrow" }, {}], [{ stopOnRed: "yes" }, {}], [{ nope: "x" }, {}], [{ at: "7pm" }, {}], [{ days: "mon,mon" }, {}], [{ days: "tue,sat" }, {}],
    [{ report: "" }, { report: " Slack \n #ops " }], [{}, { nope: "x" }], [{}, { at: "x" }], [{ report: "discord:releases" }, { report: "x" }], [{}, { report: long }]] as Array<[Record<string, string | boolean>, Record<string, string>]>).map(([values, other]) => [stored(WIDGET_SAMPLES.routineForm), "confirm", values, other] as [WidgetPayload, string, Record<string, string | boolean>, Record<string, string>]),
  [stored(WIDGET_SAMPLES.routineForm, settled), "cancel", {}, {}], [stored(WIDGET_SAMPLES.routineForm), "n999", {}, {}], [stored(WIDGET_SAMPLES.dinnerChoice), "confirm", { dish: "pizza" }, {}], [stored(WIDGET_SAMPLES.dinnerChoice), "confirm", {}, { dish: "sushi" }],
  [stored(closed), "confirm", { who: "a\n b", ok: true }, {}], [stored(closed), "confirm", { who: "a" }, {}], [stored(closed), "confirm", {}, { size: "XL" }], [stored(closed), "confirm", { who: "a", ok: true, at: "8:00" }, {}], [stored(closed), "confirm", { who: "a", ok: true, at: "9:30", plan: "x" }, {}], [stored(closed), "confirm", { who: long }, {}], [stored(closed), "confirm", { who: true }, {}],
];

const computed = {
  trees: trees.map((given) => {
    const read = parseWidgetInput(given);
    return { given, read: read.ok ? { root: read.value, text: widgetToText(read.value), advice: widgetAdvice(read.value) ?? null } : { error: read.error } };
  }),
  presses: pressed.map(([widget, ref, values, other]) => {
    const read = resolveWidgetAction(widget, ref, values, other);
    return { widget, ref, values, other, read: read.ok ? { label: read.label, action: read.action, tone: read.tone ?? null, values: read.values, other: read.other ?? {}, text: read.text } : { status: read.status, ...(read.status === 400 ? { error: read.error } : {}) } };
  }),
};

it("reads a widget the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed)}\n`);
  expect(JSON.parse(JSON.stringify(computed)), "How a widget is read, told or answered changed. Port the same change to server/rust/src/widget.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/widget-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
