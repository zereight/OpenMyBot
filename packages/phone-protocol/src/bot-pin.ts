export interface BotPinFields {
  pinned?: boolean;
  /** With `pinned`: the bot stays at the top of its own `section` instead of the pinned list at the top of the sidebar.
   * Setting `pinned` without this field clears it, so a pin that names no place is a pin at the top. */
  pinnedInSection?: boolean;
}
