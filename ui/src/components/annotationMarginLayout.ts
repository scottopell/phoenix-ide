export const MARGIN_ITEM_GAP = 8;

export interface MarginItem {
  /** Annotations the item stands for, in number order. */
  ids: readonly string[];
  number: number;
  top: number;
  height: number;
}

/** Places items beside their passages inside a layer `height` tall. Items are
 *  pushed down past each other, then up from the layer's bottom, so they never
 *  overlap or extend the layer. Items that cannot fit are left out, last first. */
export function layOutMarginItems(items: readonly MarginItem[], height: number): MarginItem[] {
  const ordered = [...items].sort((a, b) => a.top - b.top || a.number - b.number);
  let used = -MARGIN_ITEM_GAP;
  const fitting = ordered.findIndex(item => {
    used += item.height + MARGIN_ITEM_GAP;
    return used > height;
  });
  const placed = (fitting < 0 ? ordered : ordered.slice(0, fitting)).map(item => ({ ...item }));
  let floor = 0;
  for (const item of placed) {
    item.top = Math.max(item.top, floor);
    floor = item.top + item.height + MARGIN_ITEM_GAP;
  }
  let ceiling = height;
  for (const item of placed.toReversed()) {
    item.top = Math.min(item.top, ceiling - item.height);
    ceiling = item.top - MARGIN_ITEM_GAP;
  }
  return placed;
}
