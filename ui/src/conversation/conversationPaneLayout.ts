export type NavSurface = 'strip' | 'rail';
export type ConversationMargin = 'gutter' | 'cards';
export type ConversationViewportTier = 'compact' | 'desktop-narrow' | 'desktop-wide';

/** Horizontal arrangement of the conversation pane (REQ-CONV-023). A margin
 *  without a rail is unrepresentable. */
export type ConversationPaneLayout =
  | { nav: 'strip' }
  | { nav: 'rail'; railWidth: number; labelLines: 1 | 2; margin: ConversationMargin; marginWidth: number };

type RailLayout = Extract<ConversationPaneLayout, { nav: 'rail' }>;

const STRIP: ConversationPaneLayout = { nav: 'strip' };
const NARROW: RailLayout = { nav: 'rail', railWidth: 200, labelLines: 1, margin: 'gutter', marginWidth: 36 };
const WIDE: RailLayout = { nav: 'rail', railWidth: 260, labelLines: 2, margin: 'cards', marginWidth: 240 };

const NARROW_MIN_COLUMN = 520;
const WIDE_MIN_COLUMN = 640;

export const RAIL_MIN_PANE_WIDTH = NARROW.railWidth + NARROW_MIN_COLUMN + NARROW.marginWidth;
export const WIDE_MIN_PANE_WIDTH = WIDE.railWidth + WIDE_MIN_COLUMN + WIDE.marginWidth;

/** The viewport tier caps the arrangement; the pane's own width decides it.
 *  `paneWidth` is null until the pane has been measured. */
export function resolveConversationPaneLayout(
  tier: ConversationViewportTier,
  paneWidth: number | null,
): ConversationPaneLayout {
  if (tier === 'compact' || paneWidth === null || paneWidth < RAIL_MIN_PANE_WIDTH) return STRIP;
  return tier === 'desktop-wide' && paneWidth >= WIDE_MIN_PANE_WIDTH ? WIDE : NARROW;
}
