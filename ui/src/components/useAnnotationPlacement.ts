import { useLayoutEffect, useState } from 'react';
import type { ConversationMarginSlot } from '../contexts/ConversationMarginSlotContext';
import type { DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { layOutMarginItems, type MarginItem } from './annotationMarginLayout';
import { restoreReactionRange } from './reactionRange';
import { watchTranscriptGeometry } from './watchTranscriptGeometry';

export const CARD_HEIGHT = 60;
export const MARKER_NUMBER_HEIGHT = 18;
const MARKER_MIN_HEIGHT = 44;

interface Placement {
  slot: ConversationMarginSlot;
  items: readonly MarginItem[];
  /** Annotations whose passage is visible in the transcript viewport. */
  visible: readonly string[];
}

const NOWHERE: Placement = { slot: null, items: [], visible: [] };

const isShown = (rect: DOMRect) => rect.width > 0 && rect.height > 0;

function measure(annotations: readonly DraftAnnotation[], slot: ConversationMarginSlot): Placement {
  const viewport = document.getElementById('messages')?.getBoundingClientRect();
  if (!viewport) return { ...NOWHERE, slot };
  const layer = slot?.element.getBoundingClientRect();
  const visible: string[] = [];
  const items: (MarginItem & { ids: string[]; middle: number; block: Element | null })[] = [];
  for (const annotation of annotations) {
    const range = restoreReactionRange(annotation.source);
    if (!range || typeof range.getClientRects !== 'function') continue;
    const rects = Array.from(range.getClientRects()).filter(isShown);
    const first = rects[0];
    if (!first) continue;
    if (rects.some(rect => rect.bottom > viewport.top && rect.top < viewport.bottom)) visible.push(annotation.id);
    if (!slot || !layer) continue;
    const start = range.startContainer instanceof Element ? range.startContainer : range.startContainer.parentElement;
    const block = start?.closest('.agent-text-block') ?? null;
    const middle = first.top + first.height / 2;
    const group = slot.kind === 'gutter' ? items.find(item => item.block === block && Math.abs(item.middle - middle) < 2) : undefined;
    if (group) group.ids.push(annotation.id);
    else items.push({ ids: [annotation.id], number: annotation.number, top: Math.round((first.top - layer.top) * 10) / 10, height: CARD_HEIGHT, middle, block });
  }
  if (slot?.kind === 'gutter') {
    for (const item of items) {
      const listed = item.ids.length * MARKER_NUMBER_HEIGHT;
      // A group taller than the transcript's viewport shows its first number and its size.
      item.height = listed <= viewport.height ? Math.max(MARKER_MIN_HEIGHT, listed) : MARKER_MIN_HEIGHT;
    }
  }
  const placed = layOutMarginItems(items, layer?.height ?? 0).map(({ ids, number, top, height }) => ({ ids, number, top, height }));
  return { slot, items: placed, visible };
}

const same = (a: Placement, b: Placement) => a.slot === b.slot
  && JSON.stringify([a.items, a.visible]) === JSON.stringify([b.items, b.visible]);

/** Where each annotation's margin item belongs, and how many are out of view. */
export function useAnnotationPlacement(annotations: readonly DraftAnnotation[], slot: ConversationMarginSlot, enabled: boolean) {
  const [placement, setPlacement] = useState<Placement>(NOWHERE);
  useLayoutEffect(() => {
    if (!enabled) return undefined;
    return watchTranscriptGeometry(() => {
      const next = measure(annotations, slot);
      setPlacement(previous => same(previous, next) ? previous : next);
    });
  }, [annotations, slot, enabled]);
  // Items measured for another slot, or for an annotation that has left, are not shown.
  const live = new Set(annotations.map(annotation => annotation.id));
  const current = enabled && placement.slot === slot;
  const items = current
    ? placement.items.map(item => ({ ...item, ids: item.ids.filter(id => live.has(id)) })).filter(item => item.ids.length > 0)
    : [];
  const visible = new Set(current ? placement.visible : []);
  const placed = new Set(items.flatMap(item => item.ids));
  const outOfView = annotations.filter(({ id }) => !visible.has(id) || (slot !== null && !placed.has(id))).length;
  return { items, outOfView };
}
