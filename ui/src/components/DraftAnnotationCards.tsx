import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ArrowUpRight, ChevronRight, Trash2 } from 'lucide-react';
import type { AnnotationDraft, DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { useConversationMarginSlot, type ConversationMarginSlot } from '../contexts/ConversationMarginSlotContext';
import { useIsCompactLayout } from '../hooks';
import { useRegisterFocusScope } from '../hooks/useFocusScope';
import { claimTopmostEscape } from '../hooks/topmostEscape';
import type { AnnotationActions } from './annotationActions';
import { AnnotationMarginItems } from './AnnotationMarginItems';
import { AnnotationPopover } from './AnnotationPopover';
import { SelectionDialog } from './SelectionDialog';
import { AnnotationSourceMarkers } from './AnnotationSourceMarkers';
import { useAnnotationPlacement } from './useAnnotationPlacement';
import './DraftAnnotationCards.css';

const TAP_RADIUS = 24;
const notesAttached = (count: number) => count === 0 ? 'No notes attached' : `${count} note${count === 1 ? '' : 's'} attached`;

function useReturnToSource(draft: AnnotationDraft, onFound: (annotation: DraftAnnotation) => void) {
  const navigation = useRef<AbortController | null>(null);
  const [notice, setNotice] = useState('');
  useEffect(() => () => navigation.current?.abort(), [draft]);
  const cancel = () => {
    navigation.current?.abort();
    setNotice('');
  };
  const show = async (annotation: DraftAnnotation) => {
    cancel();
    const request = new AbortController();
    navigation.current = request;
    try {
      const found = await draft.returnToSource(annotation.source, request.signal);
      if (request.signal.aborted) return;
      if (found) onFound(annotation);
      else setNotice('The source passage is unavailable. Your annotation is retained.');
    } catch {
      if (!request.signal.aborted) setNotice('Could not return to the source passage. Your annotation is retained.');
    }
  };
  return { notice, show, cancel };
}

function useHiddenCounts(annotations: readonly DraftAnnotation[], rowSelector: string) {
  const scroller = useRef<HTMLDivElement | null>(null);
  const [hidden, setHidden] = useState({ above: 0, below: 0 });
  useLayoutEffect(() => {
    const element = scroller.current;
    if (!element) return;
    const measure = () => {
      const bounds = element.getBoundingClientRect();
      const rows = [...element.querySelectorAll(rowSelector)].map(row => row.getBoundingClientRect());
      const above = rows.filter(row => row.top < bounds.top - 1).length;
      const below = rows.filter(row => row.bottom > bounds.bottom + 1).length;
      setHidden(previous => previous.above === above && previous.below === below ? previous : { above, below });
    };
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    element.addEventListener('scroll', measure, { passive: true });
    measure();
    return () => { observer.disconnect(); element.removeEventListener('scroll', measure); };
  }, [annotations, rowSelector]);
  const label = [hidden.above > 0 ? `↑ ${hidden.above} above` : '', hidden.below > 0 ? `${hidden.below} more below ↓` : ''].filter(Boolean).join(' · ');
  return { scroller, label };
}

/** An open dialog takes Escape ahead of a surface beneath it that had claimed it. */
function useDialogEscape(onEscape: () => void) {
  const latest = useRef(onEscape);
  useLayoutEffect(() => { latest.current = onEscape; });
  useLayoutEffect(() => claimTopmostEscape(() => latest.current()), []);
}

function AnnotationEditor({ draft, annotation, disabled, onClose, onFound, onDelete, restoreFocusRef }: {
  draft: AnnotationDraft;
  annotation: DraftAnnotation;
  disabled: boolean;
  onClose: () => void;
  onFound: (annotation: DraftAnnotation) => void;
  onDelete: (event: MouseEvent) => void;
  restoreFocusRef: React.RefObject<HTMLElement | null>;
}) {
  useRegisterFocusScope('draft-annotation-editor');
  useDialogEscape(onClose);
  const { notice, show } = useReturnToSource(draft, onFound);
  const locked = disabled || annotation.submission !== null;
  return (
    <SelectionDialog title={`Annotation ${annotation.number}`} onClose={onClose} restoreFocusRef={restoreFocusRef} className="annotation-editor" footer={<>
      <button type="button" className="annotation-editor-delete" disabled={locked} onClick={event => onDelete(event.nativeEvent)}>Delete annotation</button>
      <button type="button" className="selection-dialog__apply" onClick={onClose}>Done</button>
    </>}>
      <div className="annotation-editor-source-heading">
        <span>Message #{annotation.source.sequenceId}</span>
        <button type="button" onClick={() => void show(annotation)}>Show in conversation <ArrowUpRight size={14} aria-hidden="true" /></button>
      </div>
      <blockquote>{annotation.source.quote}</blockquote>
      <label className="annotation-editor-label" htmlFor="draft-annotation-comment">Your comment</label>
      <textarea id="draft-annotation-comment" aria-label={`Annotation ${annotation.number} comment`} data-selection-dialog-autofocus={!locked || undefined} rows={4} value={annotation.body} disabled={locked} onChange={event => draft.edit(annotation.id, event.target.value)} />
      <p className="annotation-editor-status" role="status">{notice || (annotation.submission !== null ? 'Sending…' : 'Changes are saved to your draft as you type.')}</p>
    </SelectionDialog>
  );
}

interface DraftAnnotationCardsProps {
  draft: AnnotationDraft;
  annotations: readonly DraftAnnotation[];
  disabled: boolean;
}

/**
 * Replacing one dialog with another can put a destructive control under the pointer
 * that caused the change, where a repeated tap would activate it unread. The returned
 * predicate claims such a tap. It is positional rather than timed: interacting anywhere
 * else, or using the keyboard, releases it.
 */
function useRepeatedTapGuard(surface: string) {
  const lastTap = useRef<{ x: number; y: number } | null>(null);
  const guarded = useRef<{ x: number; y: number } | null>(null);
  const isNear = (point: { x: number; y: number }, event: MouseEvent) => Math.hypot(point.x - event.clientX, point.y - event.clientY) <= TAP_RADIUS;
  useEffect(() => {
    const down = (event: PointerEvent) => {
      lastTap.current = { x: event.clientX, y: event.clientY };
      if (guarded.current && !isNear(guarded.current, event)) guarded.current = null;
    };
    const key = () => { lastTap.current = null; guarded.current = null; };
    window.addEventListener('pointerdown', down, true);
    window.addEventListener('keydown', key, true);
    return () => { window.removeEventListener('pointerdown', down, true); window.removeEventListener('keydown', key, true); };
  }, []);
  useLayoutEffect(() => { guarded.current = lastTap.current; }, [surface]);
  return (event: MouseEvent) => event.detail > 0 && guarded.current !== null && isNear(guarded.current, event);
}

function AnnotationSheet({ draft, annotations, disabled, initialId, onClose, onFound, onEdit, onFocusRow, onHoverRow, isRepeatedTap, restoreFocusRef }: {
  draft: AnnotationDraft;
  annotations: readonly DraftAnnotation[];
  disabled: boolean;
  initialId: string | null;
  onClose: () => void;
  onFound: (annotation: DraftAnnotation) => void;
  onEdit: (annotation: DraftAnnotation) => void;
  onFocusRow: (id: string | null) => void;
  onHoverRow: ((id: string | null) => void) | undefined;
  isRepeatedTap: (event: MouseEvent) => boolean;
  restoreFocusRef: React.RefObject<HTMLElement | null>;
}) {
  useRegisterFocusScope('draft-annotation-sheet');
  useDialogEscape(onClose);
  const { notice, show, cancel } = useReturnToSource(draft, onFound);
  const { scroller, label } = useHiddenCounts(annotations, '.annotation-sheet-row:not(.is-gone)');
  const previewId = useId();
  // Rows keep their place until the sheet closes: a departing row must not move
  // another row's Remove control under the pointer.
  const [held, setHeld] = useState<readonly Pick<DraftAnnotation, 'id' | 'number'>[]>(annotations);
  const [removedIds, setRemovedIds] = useState<ReadonlySet<string>>(new Set());
  const unseen = annotations.filter(annotation => !held.some(row => row.id === annotation.id));
  if (unseen.length) setHeld([...held, ...unseen]);
  const initialRow = annotations.find(annotation => annotation.id === initialId) ?? annotations[0];
  const done = useRef<HTMLButtonElement | null>(null);
  useEffect(() => {
    scroller.current?.querySelector('[data-selection-dialog-autofocus]')?.scrollIntoView?.({ block: 'nearest' });
  }, [scroller]);
  useEffect(() => {
    // Accepted rows can unmount under keyboard focus, which drops focus to the body.
    if (document.activeElement !== document.body) return;
    (scroller.current?.querySelector<HTMLElement>('.annotation-sheet-edit') ?? done.current)?.focus({ preventScroll: true });
  }, [annotations, scroller]);
  return (
    <SelectionDialog title="Attached notes" description={<span className="annotation-sheet-count"><span>{notesAttached(annotations.length)}</span><span>{label}</span></span>}
      onClose={onClose} restoreFocusRef={restoreFocusRef} className="annotation-sheet" footer={<>
        <p className="annotation-sheet-status" role="status">{notice}</p>
        <button ref={done} type="button" className="selection-dialog__apply" onClick={onClose}>Done</button>
      </>}>
      <div ref={scroller} className="annotation-sheet-scroller">
        <ul className="annotation-sheet-list">
          {held.map(row => {
            const annotation = annotations.find(item => item.id === row.id);
            if (!annotation) return (
              <li className="annotation-sheet-row is-gone" key={row.id}>
                <span className="draft-annotation-number">{row.number}</span>
                <span>{removedIds.has(row.id) ? 'Removed' : 'No longer attached'}</span>
              </li>
            );
            const index = annotations.indexOf(annotation);
            const inFlight = annotation.submission !== null;
            const removeLocked = disabled || inFlight;
            return (
              <li className="annotation-sheet-row" key={annotation.id} data-annotation-id={annotation.id} onFocus={() => onFocusRow(annotation.id)} onBlur={() => onFocusRow(null)}
                onPointerEnter={onHoverRow && (() => onHoverRow(annotation.id))} onPointerLeave={onHoverRow && (() => onHoverRow(null))}>
                <button type="button" className="annotation-sheet-edit" aria-label={`${inFlight ? 'Inspect' : 'Edit'} annotation ${annotation.number}`} aria-haspopup="dialog"
                  aria-describedby={`${previewId}-${annotation.number}`}
                  data-selection-dialog-autofocus={annotation === initialRow || undefined}
                  onClick={() => onEdit(annotation)}>
                  <span className="draft-annotation-number">{annotation.number}</span>
                  <span className="draft-annotation-preview" id={`${previewId}-${annotation.number}`}>
                    <span className="draft-annotation-source">“{annotation.source.quote}”</span>
                    <span className="draft-annotation-comment">{annotation.body || 'No comment'}</span>
                  </span>
                  {inFlight && <span className="draft-annotation-state">Sending…</span>}
                </button>
                <button type="button" className="annotation-sheet-action" aria-label={`Show annotation ${annotation.number} in conversation`} onClick={() => void show(annotation)}>
                  <ArrowUpRight size={18} aria-hidden="true" />
                </button>
                <button type="button" className="annotation-sheet-action" aria-label={`Remove annotation ${annotation.number}`} aria-disabled={removeLocked || undefined} onClick={event => {
                  if (removeLocked || isRepeatedTap(event.nativeEvent)) return;
                  cancel();
                  const adjacent = annotations[index + 1] ?? annotations[index - 1];
                  const next = adjacent && scroller.current?.querySelector<HTMLElement>(`[data-annotation-id="${adjacent.id}"] .annotation-sheet-edit`);
                  next?.focus({ preventScroll: event.detail > 0 });
                  setRemovedIds(new Set(removedIds).add(annotation.id));
                  draft.remove(annotation.id);
                }}>
                  <Trash2 size={18} aria-hidden="true" />
                </button>
              </li>
            );
          })}
        </ul>
      </div>
    </SelectionDialog>
  );
}

type Origin = 'margin' | 'popover' | 'sheet';

type View =
  | { kind: 'closed'; locatedId: string | null }
  | { kind: 'sheet'; initialId: string | null }
  | { kind: 'popover'; ids: readonly string[]; slot: ConversationMarginSlot }
  | { kind: 'editor'; id: string; origin: Origin };

const CLOSED: View = { kind: 'closed', locatedId: null };
const NO_IDS: readonly string[] = [];

/** The card or marker that stands for an annotation. Items are portalled out of
 *  the composer, so they are found by annotation rather than by containment. */
function findItem(ids: readonly string[]): HTMLElement | null {
  return Array.from(document.querySelectorAll<HTMLElement>('.annotation-margin-item'))
    .find(item => item.dataset['annotationIds']?.split(' ').some(id => ids.includes(id))) ?? null;
}

const findChip = () => document.querySelector<HTMLElement>('.draft-annotation-chip');
const findTarget = (ids: readonly string[]) => findItem(ids) ?? findChip() ?? document.getElementById('message-input');

/** Follows focus among the items, popover rows and desktop chip, and moves it on
 *  when the element that holds it unmounts. */
function useItemFocus(onLost: () => void) {
  const focused = useRef<{ element: HTMLElement; ids: readonly string[] } | null>(null);
  const frame = useRef(0);
  useEffect(() => () => cancelAnimationFrame(frame.current), []);
  const request = useCallback((ids: readonly string[]) => {
    cancelAnimationFrame(frame.current);
    frame.current = requestAnimationFrame(() => findTarget(ids)?.focus({ preventScroll: true }));
  }, []);
  useLayoutEffect(() => {
    const lost = focused.current;
    if (!lost || lost.element.isConnected) return;
    focused.current = null;
    onLost();
    // A crossing publishes no slot for one render, so the target is resolved after it.
    cancelAnimationFrame(frame.current);
    frame.current = requestAnimationFrame(() => {
      if (document.activeElement === null || document.activeElement === document.body) findTarget(lost.ids)?.focus({ preventScroll: true });
    });
  });
  const focus = useCallback((element: HTMLElement, ids: readonly string[]) => { focused.current = { element, ids }; }, []);
  const blur = useCallback((element: HTMLElement) => {
    // Switching windows blurs the element but leaves it the document's active one.
    if (document.activeElement !== element) focused.current = null;
  }, []);
  return useMemo(() => ({ focus, blur, request }), [focus, blur, request]);
}

export function DraftAnnotationCards({ draft, annotations, disabled }: DraftAnnotationCardsProps) {
  const compact = useIsCompactLayout();
  const margin = useConversationMarginSlot();
  const slot = compact ? null : margin;
  const { items, outOfView } = useAnnotationPlacement(annotations, slot, !compact && annotations.length > 0);
  const [state, setState] = useState<{ draft: AnnotationDraft; view: View }>({ draft, view: CLOSED });
  const [hoveredIds, setHoveredIds] = useState<readonly string[] | null>(null);
  const [focusedIds, setFocusedIds] = useState<readonly string[] | null>(null);
  const returnIds = useRef<readonly string[]>(NO_IDS);
  // Resolved when focus moves, so it reflects the presentation and the dialog present by then.
  const [restoreFocus] = useState<React.RefObject<HTMLElement | null>>(() => ({
    get current() {
      const open = document.querySelector<HTMLElement>('.annotation-sheet[open], .annotation-editor[open]');
      if (open) return open.contains(document.activeElement) ? document.activeElement as HTMLElement : open;
      return findTarget(returnIds.current);
    },
  }));
  const itemFocus = useItemFocus(useCallback(() => setFocusedIds(null), []));
  const actions = useMemo((): AnnotationActions => ({
    hover: setHoveredIds,
    focus: (event, ids) => {
      itemFocus.focus(event.currentTarget, ids);
      setFocusedIds(event.currentTarget.matches(':focus-visible') ? ids : null);
    },
    blur: event => {
      itemFocus.blur(event.currentTarget);
      setFocusedIds(null);
    },
  }), [itemFocus]);
  const setView = (view: View) => setState({ draft, view });
  const { view } = state;
  const isRepeatedTap = useRepeatedTapGuard(view.kind === 'editor' ? view.id : view.kind);
  const edited = view.kind === 'editor' ? annotations.find(annotation => annotation.id === view.id) : undefined;
  const group = view.kind === 'popover' ? items.find(item => item.ids.some(id => view.ids.includes(id)))?.ids ?? view.ids : NO_IDS;
  const listed = annotations.filter(annotation => group.includes(annotation.id));
  const orphaned = view.kind === 'editor' ? !edited
    : view.kind === 'popover' && (slot?.kind !== 'gutter' || view.slot !== slot || listed.length === 0);
  if (state.draft !== draft || orphaned) {
    setState({ draft, view: CLOSED });
    setFocusedIds(null);
  }
  // An item that unmounts under the pointer reports no leave.
  if (hoveredIds && view.kind === 'closed' && !items.some(item => item.ids.some(id => hoveredIds.includes(id)))) setHoveredIds(null);
  if (!annotations.length && view.kind !== 'sheet') return null;
  const focusRow = (id: string | null) => setFocusedIds(id ? [id] : null);
  const leave = (view: View, ids: readonly string[]) => {
    returnIds.current = ids;
    setFocusedIds(null);
    setHoveredIds(null);
    setView(view);
  };
  const found = (annotation: DraftAnnotation) => leave({ kind: 'closed', locatedId: annotation.id }, NO_IDS);
  const edit = (annotation: DraftAnnotation, origin: Origin) => {
    returnIds.current = origin === 'sheet' ? NO_IDS : [annotation.id];
    setHoveredIds(null);
    setView({ kind: 'editor', id: annotation.id, origin });
  };
  const toSheet = compact || (view.kind === 'editor' && view.origin === 'sheet');
  const emphasizedIds = edited ? [edited.id]
    : hoveredIds ?? (view.kind === 'closed' && view.locatedId ? focusedIds ?? [view.locatedId] : focusedIds) ?? NO_IDS;
  const emphasized = new Set(emphasizedIds);
  const count = notesAttached(annotations.length);
  return (
    <section className={`draft-annotations${compact ? '' : ' is-faint'}`} aria-label="Annotations">
      <AnnotationSourceMarkers annotations={annotations} emphasizedIds={emphasizedIds} numbers={slot?.kind === 'gutter' ? 'none' : compact ? 'filled' : 'faint'} />
      {slot && <AnnotationMarginItems slot={slot} items={items} annotations={annotations} emphasizedIds={emphasized}
        openIds={view.kind === 'popover' ? group : NO_IDS} actions={actions} onSelect={annotation => edit(annotation, 'margin')}
        onToggle={ids => view.kind === 'popover' && ids.some(id => view.ids.includes(id))
          ? leave(CLOSED, NO_IDS)
          : leave({ kind: 'popover', ids, slot }, NO_IDS)} />}
      {view.kind === 'popover' && !orphaned && <AnnotationPopover key={view.ids.join()} annotations={listed} findAnchor={() => findItem(group)} actions={actions}
        onSelect={annotation => edit(annotation, 'popover')} onClose={() => leave(CLOSED, NO_IDS)}
        onEscape={() => { leave(CLOSED, NO_IDS); itemFocus.request(group); }} />}
      {annotations.length > 0 && <button type="button" className="draft-annotation-chip" aria-haspopup="dialog"
        onFocus={event => { if (!compact) itemFocus.focus(event.currentTarget, NO_IDS); }}
        onBlur={event => {
          itemFocus.blur(event.currentTarget);
          if (view.kind === 'closed' && view.locatedId) setView(CLOSED);
        }} onClick={() => leave({ kind: 'sheet', initialId: null }, NO_IDS)}>
        <span className="draft-annotation-chip-label">{compact || outOfView === 0 ? count : `${count} · ${outOfView} out of view`}</span>
        {compact && <ChevronRight size={14} aria-hidden="true" />}
      </button>}
      {view.kind === 'sheet' && <AnnotationSheet draft={draft} annotations={annotations} disabled={disabled} initialId={view.initialId}
        onClose={() => leave(CLOSED, NO_IDS)} onFound={found} onEdit={annotation => edit(annotation, 'sheet')} onFocusRow={focusRow}
        onHoverRow={compact ? undefined : id => setHoveredIds(id ? [id] : null)} isRepeatedTap={isRepeatedTap} restoreFocusRef={restoreFocus} />}
      {edited && <AnnotationEditor key={edited.id} draft={draft} annotation={edited} disabled={disabled}
        onClose={() => leave(toSheet ? { kind: 'sheet', initialId: edited.id } : CLOSED, toSheet ? NO_IDS : [edited.id])} onFound={found} onDelete={event => {
          if (isRepeatedTap(event)) return;
          const index = annotations.indexOf(edited);
          const adjacent = annotations[index + 1] ?? annotations[index - 1];
          if (toSheet && adjacent) leave({ kind: 'sheet', initialId: adjacent.id }, NO_IDS);
          else leave(CLOSED, adjacent ? [adjacent.id] : NO_IDS);
          draft.remove(edited.id);
        }} restoreFocusRef={restoreFocus} />}
    </section>
  );
}
