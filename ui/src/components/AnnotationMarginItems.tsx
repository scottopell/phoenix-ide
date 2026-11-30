import { useId } from 'react';
import { createPortal } from 'react-dom';
import type { ConversationMarginSlot } from '../contexts/ConversationMarginSlotContext';
import type { DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { annotationHandlers, editLabel, type AnnotationActions } from './annotationActions';
import type { MarginItem } from './annotationMarginLayout';
import { MARKER_NUMBER_HEIGHT } from './useAnnotationPlacement';

/** Cards or gutter markers, portalled as direct children of the margin slot so
 *  that nothing but an item receives pointer input there. */
export function AnnotationMarginItems({ slot, items, annotations, emphasizedIds, openIds, actions, onSelect, onToggle }: {
  slot: NonNullable<ConversationMarginSlot>;
  items: readonly MarginItem[];
  annotations: readonly DraftAnnotation[];
  emphasizedIds: ReadonlySet<string>;
  openIds: readonly string[];
  actions: AnnotationActions;
  onSelect: (annotation: DraftAnnotation) => void;
  onToggle: (ids: readonly string[]) => void;
}) {
  const previewId = useId();
  return createPortal(items.map(item => {
    const own = annotations.filter(annotation => item.ids.includes(annotation.id));
    const first = own[0];
    if (!first) return null;
    const shared = {
      type: 'button' as const,
      'data-annotation-ids': item.ids.join(' '),
      'aria-haspopup': 'dialog' as const,
      style: { top: item.top, height: item.height },
      ...annotationHandlers(item.ids, actions),
    };
    if (slot.kind === 'cards') {
      const inFlight = first.submission !== null;
      return (
        <button key={first.id} {...shared} className={`annotation-margin-item annotation-card${emphasizedIds.has(first.id) ? ' is-emphasized' : ''}`}
          aria-label={editLabel(first)} aria-describedby={`${previewId}-${first.number}`} onClick={() => onSelect(first)}>
          <span className="annotation-card-number">{first.number}</span>
          <span className="annotation-card-text">
            <span className="annotation-card-comment">{first.body || 'No comment'}</span>
            {inFlight && <span className="annotation-card-state">Sending…</span>}
          </span>
          <span id={`${previewId}-${first.number}`} hidden>{`“${first.source.quote}” ${first.body || 'No comment'}${inFlight ? ' Sending…' : ''}`}</span>
        </button>
      );
    }
    const listed = own.length * MARKER_NUMBER_HEIGHT <= item.height;
    return (
      <button key={first.id} {...shared} className="annotation-margin-item annotation-marker"
        aria-label={`Annotation${own.length === 1 ? '' : 's'} ${own.map(annotation => annotation.number).join(', ')}`}
        aria-expanded={item.ids.some(id => openIds.includes(id))} onClick={() => onToggle(item.ids)}>
        {(listed ? own : [first]).map(annotation => (
          <span key={annotation.id} className={emphasizedIds.has(annotation.id) ? 'is-emphasized' : undefined}>{annotation.number}</span>
        ))}
        {!listed && <span>({own.length})</span>}
      </button>
    );
  }), slot.element);
}
