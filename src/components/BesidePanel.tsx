import { X } from "lucide-react";
import { useEffect, useRef, type HTMLAttributes, type ReactNode } from "react";
import { useCaptionChrome } from "@/components/DesktopCapabilities";
import { setBesidePanel } from "@/lib/beside-panel";
import { t } from "@/lib/i18n";
import { useRoomPanel } from "@/lib/room-panel";
import { useInboxPanel } from "@/state/inbox";
import { useStoreSelector } from "@/state/store-select";
import { useSidePanelLeave } from "./bot-panel/side-panel";
import { PANEL_MIN_WIDTH, useComputerPanelResize } from "./computer-panel-resize";

/** The frame of the side chat, the changed files and the way of working. One panel has that side at a time: this one gives way when
 * another opens. */
export function BesidePanel({ title, note, actions, closeLabel, onClosed, children, ...rest }: Omit<HTMLAttributes<HTMLElement>, "title"> & {
  title: string;
  note: string;
  actions?: ReactNode;
  closeLabel: string;
  onClosed?: () => void;
}) {
  const { dragProps } = useCaptionChrome();
  const { panelWidth, maxWidth, separatorRef, separatorWidth, onSeparatorKeyDown, onResizeStart, onResizeMove, onResizeEnd } = useComputerPanelResize({ key: "omb-side-chat-width" });
  const asideRef = useRef<HTMLElement>(null);
  useSidePanelLeave(asideRef);
  const inboxOpen = useInboxPanel().open, roomPanel = useRoomPanel();
  const otherOpen = useStoreSelector((s) => s.computerOpen || s.settingsOpen || s.inspectorOpen || s.activityOpen || s.notificationsOpen || Boolean(s.forkPanel)) || inboxOpen || roomPanel !== null;
  const hadOther = useRef(otherOpen);
  useEffect(() => {
    if (otherOpen && !hadOther.current) setBesidePanel(null);
    hadOther.current = otherOpen;
  }, [otherOpen]);
  const close = () => {
    onClosed?.();
    setBesidePanel(null);
    document.querySelector<HTMLTextAreaElement>('main [data-tour="composer"] textarea')?.focus();
  };
  return (
    <aside ref={asideRef} aria-label={title} {...rest} style={{ width: panelWidth, ["--side-panel-w" as string]: `${panelWidth}px` }}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || event.defaultPrevented || event.nativeEvent.isComposing) return;
        event.stopPropagation();
        close();
      }}
      className="flex h-full shrink-0 flex-col border-s-[0.5px] border-edge bg-app md:animate-panel-beside-in rtl:[--side-panel-toward:-1] motion-reduce:animate-none">
      <div className="relative flex min-h-0 flex-1 flex-col">
        <div ref={separatorRef} role="separator" aria-orientation="vertical" aria-label={t("computer.resizeAria")}
          aria-valuemin={PANEL_MIN_WIDTH} aria-valuemax={maxWidth} aria-valuenow={separatorWidth ?? undefined} tabIndex={0}
          onKeyDown={onSeparatorKeyDown} onPointerDown={onResizeStart} onPointerMove={onResizeMove} onPointerUp={onResizeEnd} onPointerCancel={onResizeEnd}
          className="absolute inset-y-0 start-0 z-10 w-1.5 cursor-col-resize hover:bg-accent/40 focus-visible:bg-accent/60" />
        <header {...dragProps} className="flex shrink-0 items-center gap-2 px-3 py-2.5">
          <div className="min-w-0 flex-1">
            <h2 className="truncate text-[15px] font-semibold leading-5 text-ink">{title}</h2>
            <p className="truncate text-[12px] leading-4 text-ink-secondary">{note}</p>
          </div>
          {actions}
          <button type="button" className="ui-icon-button shrink-0" aria-label={closeLabel} title={closeLabel} onClick={close}><X size={16} aria-hidden="true" /></button>
        </header>
        {children}
      </div>
    </aside>
  );
}
