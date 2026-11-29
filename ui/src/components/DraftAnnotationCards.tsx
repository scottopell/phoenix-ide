import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { ArrowUpRight, ChevronRight, Trash2 } from 'lucide-react';
import type { AnnotationDraft, DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { useIsCompactLayout } from '../hooks';
import { useRegisterFocusScope } from '../hooks/useFocusScope';
import { SelectionDialog } from './SelectionDialog';
import { AnnotationSourceMarkers } from './AnnotationSourceMarkers';
import './DraftAnnotationCards.css';

const STRIP_HEIGHT = 44;
const notesAttached = (count: number) => `${count} note${count === 1 ? '' : 's'} attached`;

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

function useHiddenCounts(annotations: readonly DraftAnnotation[], rowSelector: string, exposedHeight?: number) {
  const scroller = useRef<HTMLDivElement | null>(null);
  const [hidden, setHidden] = useState({ above: 0, below: 0 });
  useLayoutEffect(() => {
    const element = scroller.current;
    if (!element) return;
    const measure = () => {
      const bounds = element.getBoundingClientRect();
      const rows = [...element.querySelectorAll(rowSelector)].map(row => row.getBoundingClientRect());
      const above = rows.filter(row => row.top < bounds.top - 1).length;
      const below = rows.filter(row => row.top + (exposedHeight ?? row.height) > bounds.bottom + 1).length;
      setHidden(previous => previous.above === above && previous.below === below ? previous : { above, below });
    };
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    element.addEventListener('scroll', measure, { passive: true });
    measure();
    return () => { observer.disconnect(); element.removeEventListener('scroll', measure); };
  }, [annotations, rowSelector, exposedHeight]);
  const label = [hidden.above > 0 ? `↑ ${hidden.above} above` : '', hidden.below > 0 ? `${hidden.below} more below ↓` : ''].filter(Boolean).join(' · ');
  return { scroller, label };
}

function AnnotationEditor({ draft, annotation, disabled, onClose, onFound, onDelete, restoreFocusRef }: {
  draft: AnnotationDraft;
  annotation: DraftAnnotation;
  disabled: boolean;
  onClose: () => void;
  onFound: (annotation: DraftAnnotation) => void;
  onDelete: () => void;
  restoreFocusRef: React.RefObject<HTMLElement | null>;
}) {
  useRegisterFocusScope('draft-annotation-editor');
  const { notice, show } = useReturnToSource(draft, onFound);
  const locked = disabled || annotation.submission !== null;
  return (
    <SelectionDialog title={`Annotation ${annotation.number}`} onClose={onClose} restoreFocusRef={restoreFocusRef} className="annotation-editor" footer={<>
      <button type="button" className="annotation-editor-delete" disabled={locked} onClick={onDelete}>Delete annotation</button>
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

function AnnotationSheet({ draft, annotations, disabled, initialId, onClose, onFound, onEdit, onFocusRow, restoreFocusRef }: {
  draft: AnnotationDraft;
  annotations: readonly DraftAnnotation[];
  disabled: boolean;
  initialId: string | null;
  onClose: () => void;
  onFound: (annotation: DraftAnnotation) => void;
  onEdit: (annotation: DraftAnnotation) => void;
  onFocusRow: (id: string | null) => void;
  restoreFocusRef: React.RefObject<HTMLElement | null>;
}) {
  useRegisterFocusScope('draft-annotation-sheet');
  const { notice, show, cancel } = useReturnToSource(draft, onFound);
  const { scroller, label } = useHiddenCounts(annotations, '.annotation-sheet-row');
  const previewId = useId();
  const initialRow = annotations.find(annotation => annotation.id === initialId) ?? annotations[0];
  const editButtons = () => [...scroller.current!.querySelectorAll<HTMLButtonElement>('.annotation-sheet-edit')];
  useEffect(() => {
    scroller.current?.querySelector('[data-selection-dialog-autofocus]')?.scrollIntoView?.({ block: 'nearest' });
  }, [scroller]);
  useEffect(() => {
    // Accepted rows can unmount under keyboard focus, which drops focus to the body.
    if (document.activeElement === document.body) scroller.current?.querySelector<HTMLElement>('.annotation-sheet-edit')?.focus();
  }, [annotations, scroller]);
  return (
    <SelectionDialog title="Attached notes" description={<span className="annotation-sheet-count"><span>{notesAttached(annotations.length)}</span><span>{label}</span></span>}
      onClose={onClose} restoreFocusRef={restoreFocusRef} className="annotation-sheet" footer={<>
        <p className="annotation-sheet-status" role="status">{notice}</p>
        <button type="button" className="selection-dialog__apply" onClick={onClose}>Done</button>
      </>}>
      <div ref={scroller} className="annotation-sheet-scroller">
        <ul className="annotation-sheet-list">
          {annotations.map((annotation, index) => {
            const inFlight = annotation.submission !== null;
            const removeLocked = disabled || inFlight;
            return (
              <li className="annotation-sheet-row" key={annotation.id} onFocus={() => onFocusRow(annotation.id)} onBlur={() => onFocusRow(null)}>
                <button type="button" className="annotation-sheet-edit" aria-label={`Edit annotation ${annotation.number}`} aria-haspopup="dialog"
                  aria-describedby={`${previewId}-${annotation.number}`} aria-disabled={inFlight || undefined}
                  data-selection-dialog-autofocus={annotation === initialRow || undefined}
                  onClick={() => { if (!inFlight) onEdit(annotation); }}>
                  <span className="draft-annotation-number">{annotation.number}</span>
                  <span className="draft-annotation-preview" id={`${previewId}-${annotation.number}`}>
                    <span className="draft-annotation-source">“{annotation.source.quote}”</span>
                    <span className="draft-annotation-comment">{annotation.body || 'No comment'}</span>
                    {inFlight && <span className="annotation-sheet-state">Sending…</span>}
                  </span>
                </button>
                <button type="button" className="annotation-sheet-action" aria-label={`Show annotation ${annotation.number} in conversation`} onClick={() => void show(annotation)}>
                  <ArrowUpRight size={18} aria-hidden="true" />
                </button>
                <button type="button" className="annotation-sheet-action" aria-label={`Remove annotation ${annotation.number}`} aria-disabled={removeLocked || undefined} onClick={() => {
                  if (removeLocked) return;
                  cancel();
                  const buttons = editButtons();
                  (buttons[index + 1] ?? buttons[index - 1])?.focus();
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

type CompactView =
  | { kind: 'closed'; locatedId: string | null }
  | { kind: 'sheet'; initialId: string | null }
  | { kind: 'editor'; id: string };

const CLOSED: CompactView = { kind: 'closed', locatedId: null };

function CompactAnnotations({ draft, annotations, disabled }: DraftAnnotationCardsProps) {
  const [state, setState] = useState<{ draft: AnnotationDraft; view: CompactView }>({ draft, view: CLOSED });
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const chip = useRef<HTMLButtonElement | null>(null);
  // Read when a dialog's deferred focus restoration runs, so a sheet and editor
  // replacing each other leave focus inside whichever dialog is open by then.
  const [restoreFocus] = useState<React.RefObject<HTMLElement | null>>(() => ({
    get current() {
      const open = document.querySelector<HTMLElement>('.annotation-sheet[open], .annotation-editor[open]');
      if (open) return open.contains(document.activeElement) ? document.activeElement as HTMLElement : open;
      return chip.current ?? document.getElementById('message-input');
    },
  }));
  const setView = (view: CompactView) => setState({ draft, view });
  const { view } = state;
  const edited = view.kind === 'editor' ? annotations.find(annotation => annotation.id === view.id) : undefined;
  const orphaned = view.kind === 'editor' ? !edited : view.kind === 'sheet' && !annotations.length;
  if (state.draft !== draft || orphaned) {
    setState({ draft, view: CLOSED });
    setFocusedId(null);
  }
  if (!annotations.length) return null;
  const close = () => { setFocusedId(null); setView(CLOSED); };
  const found = (annotation: DraftAnnotation) => {
    setFocusedId(null);
    setView({ kind: 'closed', locatedId: annotation.id });
  };
  const emphasizedId = edited?.id ?? (view.kind === 'closed' ? view.locatedId : focusedId);
  return (
    <section className="draft-annotations" aria-label="Annotations">
      <AnnotationSourceMarkers annotations={annotations} emphasizedId={emphasizedId} showAllNumbers />
      <button ref={chip} type="button" className="draft-annotation-chip" aria-haspopup="dialog" onBlur={() => {
        if (view.kind === 'closed' && view.locatedId) setView(CLOSED);
      }} onClick={() => setView({ kind: 'sheet', initialId: null })}>
        <span className="draft-annotation-chip-label">{notesAttached(annotations.length)}</span>
        <ChevronRight size={14} aria-hidden="true" />
      </button>
      {view.kind === 'sheet' && <AnnotationSheet draft={draft} annotations={annotations} disabled={disabled} initialId={view.initialId}
        onClose={close} onFound={found} onEdit={annotation => setView({ kind: 'editor', id: annotation.id })} onFocusRow={setFocusedId} restoreFocusRef={restoreFocus} />}
      {edited && <AnnotationEditor key={edited.id} draft={draft} annotation={edited} disabled={disabled}
        onClose={() => setView({ kind: 'sheet', initialId: edited.id })} onFound={found} onDelete={() => {
          const index = annotations.indexOf(edited);
          const adjacent = annotations[index + 1] ?? annotations[index - 1];
          setView(adjacent ? { kind: 'sheet', initialId: adjacent.id } : CLOSED);
          draft.remove(edited.id);
        }} restoreFocusRef={restoreFocus} />}
    </section>
  );
}

export function DraftAnnotationCards(props: DraftAnnotationCardsProps) {
  return useIsCompactLayout() ? <CompactAnnotations {...props} /> : <AnnotationStack {...props} />;
}

function AnnotationStack({ draft, annotations, disabled }: DraftAnnotationCardsProps) {
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [hoveredId, setHoveredId] = useState<string | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const previewId = useId();
  const restoreFocus = useRef<HTMLElement | null>(null);
  const section = useRef<HTMLElement | null>(null);
  const { scroller, label } = useHiddenCounts(annotations, '.draft-annotation', STRIP_HEIGHT);
  const selected = annotations.find(annotation => annotation.id === selectedId);
  const emphasizedId = selected?.id
    ?? annotations.find(annotation => annotation.id === hoveredId)?.id
    ?? annotations.find(annotation => annotation.id === focusedId)?.id
    ?? null;
  if (!annotations.length) return null;
  return (
    <section ref={section} className="draft-annotations" aria-label="Annotations">
      <AnnotationSourceMarkers annotations={annotations} emphasizedId={emphasizedId} />
      <div className="draft-annotation-heading">
        <span>{annotations.length} annotation{annotations.length === 1 ? '' : 's'}</span>
        <span>{label}</span>
      </div>
      <div ref={scroller} className="draft-annotation-scroller" tabIndex={label ? 0 : undefined} aria-label="Scroll annotations">
        <div className="draft-annotation-stack">
          {annotations.map(annotation => (
            <button type="button" className={`draft-annotation${annotation.id === emphasizedId ? ' is-emphasized' : ''}`} key={annotation.id}
              aria-label={`Edit annotation ${annotation.number}`} aria-haspopup="dialog" aria-describedby={`${previewId}-${annotation.number}`}
              onPointerEnter={event => { if (event.pointerType !== 'touch') setHoveredId(annotation.id); }} onPointerLeave={() => setHoveredId(null)}
              onFocus={() => setFocusedId(annotation.id)} onBlur={() => setFocusedId(null)} onClick={event => {
              restoreFocus.current = event.currentTarget;
              setSelectedId(annotation.id);
            }}>
              <span className="draft-annotation-number">{annotation.number}</span>
              <span className="draft-annotation-preview" id={`${previewId}-${annotation.number}`}>
                <span className="draft-annotation-source">“{annotation.source.quote}”</span>
                <span className="draft-annotation-comment">{annotation.body || 'No comment'}</span>
              </span>
              {annotation.submission !== null && <span className="draft-annotation-state">Sending…</span>}
              <ChevronRight size={14} aria-hidden="true" />
            </button>
          ))}
        </div>
      </div>
      {selected && <AnnotationEditor key={selected.id} draft={draft} annotation={selected} disabled={disabled} onClose={() => setSelectedId(null)} onFound={() => setSelectedId(null)} onDelete={() => {
        const buttons = section.current!.querySelectorAll<HTMLButtonElement>('.draft-annotation');
        const index = annotations.indexOf(selected);
        restoreFocus.current = buttons[index + 1] ?? buttons[index - 1] ?? document.getElementById('message-input');
        draft.remove(selected.id);
        setSelectedId(null);
      }} restoreFocusRef={restoreFocus} />}
    </section>
  );
}
