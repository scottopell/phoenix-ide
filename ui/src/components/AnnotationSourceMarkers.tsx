import { useLayoutEffect, useState } from 'react';
import { createPortal } from 'react-dom';
import type { DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { restoreReactionRange } from './reactionRange';

const NUMBER_HEIGHT = 18;
const MIN_NUMBER_HEIGHT = 10;
const MARKER_GAP = 2;

interface Marker {
  numbers: number[];
  left: number;
  top: number;
  numberHeight: number;
  height: number;
}

/** Lays groups out inside `bounds`, tightening numbers before clipping the last ones. */
function layOutMarkers(markers: Marker[], bounds: DOMRect): Marker[] {
  const count = markers.reduce((total, marker) => total + marker.numbers.length, 0);
  const available = bounds.height - (markers.length - 1) * MARKER_GAP;
  const numberHeight = Math.max(MIN_NUMBER_HEIGHT, Math.min(NUMBER_HEIGHT, available / count));
  const heightOf = (marker: Marker) => marker.numbers.length * numberHeight;
  const ordered = markers.map(marker => ({ ...marker })).sort((a, b) => a.top - b.top);
  const pushDown = () => {
    let floor = bounds.top;
    for (const marker of ordered) {
      marker.top = Math.max(marker.top, floor);
      floor = marker.top + heightOf(marker) + MARKER_GAP;
    }
  };
  pushDown();
  let ceiling = bounds.bottom;
  for (const marker of ordered.toReversed()) {
    marker.top = Math.min(marker.top, ceiling - heightOf(marker));
    ceiling = marker.top - MARKER_GAP;
  }
  // Only groups that cannot all fit are still out of bounds here.
  pushDown();
  for (const marker of ordered) {
    marker.numberHeight = numberHeight;
    marker.height = Math.min(heightOf(marker), bounds.bottom - marker.top);
  }
  return ordered.filter(marker => marker.height > 0);
}

/** Numbers beside passages, and the emphasis of `emphasizedIds` on the passages
 *  themselves. `none` paints the emphasis alone. */
export function AnnotationSourceMarkers({ annotations, emphasizedIds, numbers }: {
  annotations: readonly DraftAnnotation[];
  emphasizedIds: readonly string[];
  numbers: 'filled' | 'faint' | 'none';
}) {
  const [markers, setMarkers] = useState<Marker[]>([]);
  const emphasizedKey = emphasizedIds.join(' ');
  const emphasizedNumbers = new Set(annotations.filter(annotation => emphasizedIds.includes(annotation.id)).map(annotation => annotation.number));
  const numbered = numbers !== 'none';
  useLayoutEffect(() => {
    const registry = typeof CSS !== 'undefined' ? CSS.highlights : undefined;
    const highlight = registry && typeof Highlight !== 'undefined' ? new Highlight() : null;
    if (highlight) {
      highlight.priority = 1;
      registry!.set('phoenix-focused-annotation', highlight);
    }
    const emphasized = new Set(emphasizedKey.split(' '));
    let frame = 0;
    let observedTranscript: HTMLElement | null = null;
    const paint = () => {
      frame = 0;
      highlight?.clear();
      const transcript = document.getElementById('messages');
      if (transcript !== observedTranscript) {
        if (observedTranscript) resize.unobserve(observedTranscript);
        if (transcript) resize.observe(transcript);
        observedTranscript = transcript;
      }
      const bounds = transcript?.getBoundingClientRect();
      const next: Marker[] = [];
      for (const annotation of annotations) {
        const range = restoreReactionRange(annotation.source);
        if (!range) continue;
        if (emphasized.has(annotation.id)) highlight?.add(range);
        if (!numbered || !bounds || typeof range.getClientRects !== 'function') continue;
        const rect = Array.from(range.getClientRects()).find(rect => rect.width > 0 && rect.height > 0 && rect.top >= bounds.top && rect.bottom <= bounds.bottom);
        if (!rect) continue;
        const start = range.startContainer.nodeType === Node.ELEMENT_NODE ? range.startContainer as Element : range.startContainer.parentElement;
        const block = start?.closest('.agent-text-block');
        if (!block) continue;
        const left = Math.max(1, block.getBoundingClientRect().left - 21);
        const top = rect.top + (rect.height - 18) / 2;
        const shared = next.find(marker => Math.abs(marker.top - top) < 2 && Math.abs(marker.left - left) < 2);
        if (shared) shared.numbers.push(annotation.number);
        else next.push({ numbers: [annotation.number], left, top, numberHeight: NUMBER_HEIGHT, height: NUMBER_HEIGHT });
      }
      const placed = bounds && next.length > 0 ? layOutMarkers(next, bounds) : [];
      setMarkers(previous => JSON.stringify(previous) === JSON.stringify(placed) ? previous : placed);
    };
    const schedule = () => { if (!frame) frame = requestAnimationFrame(paint); };
    const observer = new MutationObserver(schedule);
    observer.observe(document.body, { subtree: true, childList: true, characterData: true });
    const resize = new ResizeObserver(schedule);
    resize.observe(document.body);
    document.addEventListener('scroll', schedule, true);
    window.addEventListener('resize', schedule);
    window.visualViewport?.addEventListener('resize', schedule);
    window.visualViewport?.addEventListener('scroll', schedule);
    paint();
    return () => {
      observer.disconnect();
      resize.disconnect();
      cancelAnimationFrame(frame);
      document.removeEventListener('scroll', schedule, true);
      window.removeEventListener('resize', schedule);
      window.visualViewport?.removeEventListener('resize', schedule);
      window.visualViewport?.removeEventListener('scroll', schedule);
      if (highlight && registry?.get('phoenix-focused-annotation') === highlight) registry.delete('phoenix-focused-annotation');
    };
  }, [annotations, emphasizedKey, numbered]);

  return createPortal(<div className="annotation-source-markers" aria-hidden="true">
    {markers.map(marker => {
      const active = marker.numbers.some(number => emphasizedNumbers.has(number));
      return <span key={marker.numbers.join(',')} className={`annotation-source-marker is-listed${numbers === 'faint' ? ' is-faint' : ''}${active ? ' is-emphasized' : ''}`} style={{ left: marker.left, top: marker.top, height: marker.height }} title={`Annotation${marker.numbers.length > 1 ? 's' : ''} ${marker.numbers.join(', ')}`}>
        {marker.numbers.map(number => <span key={number} style={{ lineHeight: `${marker.numberHeight}px` }} className={`annotation-source-number${emphasizedNumbers.has(number) ? ' is-emphasized' : ''}`}>{number}</span>)}
      </span>;
    })}
  </div>, document.body);
}
