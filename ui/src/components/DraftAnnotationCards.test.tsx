import { useSyncExternalStore } from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AnnotationDraftStore, type AnnotationDraft, type DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { setTestViewportWidth } from '../testFixtures/viewport';
vi.mock('./AnnotationSourceMarkers', () => ({
  AnnotationSourceMarkers: ({ annotations, emphasizedId }: { annotations: readonly DraftAnnotation[]; emphasizedId: string | null }) =>
    <div data-testid="emphasized">{annotations.find(item => item.id === emphasizedId)?.number ?? 'none'}</div>,
}));

import { DraftAnnotationCards } from './DraftAnnotationCards';

const source = { messageId: 'answer', sequenceId: 2, quote: 'The complete original passage.' };
function Harness({ draft }: { draft: AnnotationDraft }) {
  const annotations = useSyncExternalStore(draft.subscribe, draft.getSnapshot);
  return <><textarea id="message-input" aria-label="Message" /><DraftAnnotationCards draft={draft} annotations={annotations} disabled={false} /></>;
}
function setup() {
  const draft = new AnnotationDraftStore().forScope('a');
  draft.add({ source, body: 'First comment' });
  draft.add({ source, body: 'Second comment' });
  render(<Harness draft={draft} />);
  return draft;
}

describe('annotation stack editor', () => {
  beforeEach(() => setTestViewportWidth(1440));
  afterEach(() => setTestViewportWidth(1024));

  it('edits the selected record in a modal, saves on Escape, and restores focus to the same strip', async () => {
    const draft = setup();
    expect(screen.getByText('2 annotations')).toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: /Annotation/ })).not.toBeInTheDocument();
    const second = screen.getByRole('button', { name: 'Edit annotation 2' });
    fireEvent.click(second);
    const editor = screen.getByRole('textbox', { name: 'Annotation 2 comment' });
    expect(editor).toHaveFocus();
    expect(screen.getByRole('dialog')).toHaveTextContent(source.quote);
    fireEvent.change(editor, { target: { value: 'A small tweak' } });
    fireEvent.keyDown(editor, { key: 'Escape' });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await waitFor(() => expect(second).toHaveFocus());
    expect(draft.getSnapshot().map(item => item.body)).toEqual(['First comment', 'A small tweak']);
    expect(screen.getAllByRole('button', { name: /Edit annotation/ })).toEqual([screen.getByRole('button', { name: 'Edit annotation 1' }), second]);
    fireEvent.click(second);
    expect(screen.getByRole('textbox', { name: 'Annotation 2 comment' })).toHaveValue('A small tweak');
  });

  it('deletes only the chosen record, preserves numbering, and focuses the next strip', async () => {
    const draft = setup();
    act(() => draft.add({ source, body: 'Third comment' }));
    fireEvent.click(screen.getByRole('button', { name: 'Edit annotation 2' }));
    fireEvent.click(screen.getByRole('button', { name: 'Delete annotation' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(draft.getSnapshot().map(item => item.number)).toEqual([1, 3]);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Edit annotation 3' })).toHaveFocus());
    act(() => draft.add({ source, body: 'Fourth comment' }));
    expect(screen.getByRole('button', { name: 'Edit annotation 4' })).toHaveTextContent('Fourth comment');
  });

  it('returns focus to the composer after deleting the last annotation', async () => {
    const draft = new AnnotationDraftStore().forScope('a');
    draft.add({ source, body: 'Only comment' });
    render(<Harness draft={draft} />);
    fireEvent.click(screen.getByRole('button', { name: 'Edit annotation 1' }));
    fireEvent.click(screen.getByRole('button', { name: 'Delete annotation' }));
    expect(screen.queryByRole('region', { name: 'Annotations' })).not.toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole('textbox', { name: 'Message' })).toHaveFocus());
  });

  it('retains the editor on unavailable source, then closes after a successful source return', async () => {
    const draft = setup();
    const navigate = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    draft.registerNavigator(navigate);
    fireEvent.click(screen.getByRole('button', { name: 'Edit annotation 1' }));
    fireEvent.click(screen.getByRole('button', { name: /Show in conversation/ }));
    await screen.findByText('The source passage is unavailable. Your annotation is retained.');
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /Show in conversation/ }));
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(navigate).toHaveBeenLastCalledWith(source, expect.any(AbortSignal));
    expect(draft.getSnapshot()).toHaveLength(2);
  });

  it('closes an inspected in-flight annotation when its batch is accepted', () => {
    const draft = setup();
    let submission!: ReturnType<AnnotationDraft['beginSubmission']>;
    act(() => { submission = draft.beginSubmission(); });
    fireEvent.click(screen.getByRole('button', { name: 'Edit annotation 1' }));
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Delete annotation' })).toBeDisabled();
    act(() => draft.finishSubmission(submission, true));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });
});

const chip = () => screen.getByRole('button', { name: /notes? attached$/ });
const row = (number: number) => screen.getByRole('button', { name: `Edit annotation ${number}` });
const openSheet = () => {
  fireEvent.click(chip());
  return screen.getByRole('dialog', { name: 'Attached notes' });
};
const frames = () => act(async () => {
  await new Promise(requestAnimationFrame);
  await new Promise(requestAnimationFrame);
});

describe('compact annotation chip and sheet', () => {
  beforeEach(() => setTestViewportWidth(390));
  afterEach(() => setTestViewportWidth(1024));

  it('replaces the stack with a counted chip and no bulk removal', () => {
    const draft = setup();
    expect(chip()).toHaveTextContent('2 notes attached');
    expect(screen.queryByText('2 annotations')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /annotation/i })).not.toBeInTheDocument();
    act(() => draft.remove(draft.getSnapshot()[0]!.id));
    expect(chip()).toHaveTextContent('1 note attached');
  });

  it.each([[1024, true], [1025, false]])('at %ipx, compact presentation is %s', (width, compact) => {
    setTestViewportWidth(width);
    setup();
    expect(screen.queryByRole('button', { name: '2 notes attached' }) !== null).toBe(compact);
    expect(screen.queryByText('2 annotations') === null).toBe(compact);
  });

  it('lists notes in creation order with number, excerpt, and comment, then returns focus to the chip', async () => {
    setup();
    expect(openSheet()).toHaveTextContent('2 notes attached');
    const rows = screen.getAllByRole('button', { name: /Edit annotation/ });
    expect(rows.map(item => item.textContent)).toEqual([`1“${source.quote}”First comment`, `2“${source.quote}”Second comment`]);
    expect(rows[0]).toHaveFocus();
    fireEvent.keyDown(rows[0]!, { key: 'Escape' });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await frames();
    expect(chip()).toHaveFocus();
  });

  it.each(['Done', 'Escape'])('replaces the sheet with the editor and returns to its row on %s', async how => {
    const draft = setup();
    openSheet();
    fireEvent.click(row(2));
    expect(screen.getAllByRole('dialog')).toHaveLength(1);
    const editor = screen.getByRole('textbox', { name: 'Annotation 2 comment' });
    await frames();
    expect(editor).toHaveFocus();
    fireEvent.change(editor, { target: { value: 'A small tweak' } });
    if (how === 'Done') fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    else fireEvent.keyDown(editor, { key: 'Escape' });
    expect(screen.getAllByRole('dialog')).toHaveLength(1);
    await frames();
    expect(row(2)).toHaveFocus();
    expect(row(2)).toHaveTextContent('A small tweak');
    expect(draft.getSnapshot()).toHaveLength(2);
  });

  it.each([
    ['row', (number: number) => fireEvent.click(screen.getByRole('button', { name: `Remove annotation ${number}` }))],
    ['editor', (number: number) => {
      fireEvent.click(row(number));
      fireEvent.click(screen.getByRole('button', { name: 'Delete annotation' }));
    }],
  ] as const)('after deleting from the %s, focuses the next row, the previous row, then the composer', async (_, remove) => {
    const draft = setup();
    act(() => draft.add({ source, body: 'Third comment' }));
    openSheet();
    remove(2);
    await frames();
    expect(row(3)).toHaveFocus();
    remove(3);
    await frames();
    expect(row(1)).toHaveFocus();
    remove(1);
    if (screen.queryByRole('dialog')) {
      // Row removal holds the emptied sheet so a repeated tap cannot reach the composer.
      expect(screen.getByRole('dialog')).toHaveTextContent('No notes attached');
      expect(screen.getByRole('button', { name: 'Done' })).toHaveFocus();
      fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    }
    await frames();
    expect(screen.getByRole('textbox', { name: 'Message' })).toHaveFocus();
    act(() => draft.add({ source, body: 'Fourth comment' }));
    expect(chip()).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('focuses the chip when the edited annotation leaves but others remain', async () => {
    const draft = setup();
    openSheet();
    fireEvent.click(row(1));
    act(() => draft.remove(draft.getSnapshot()[0]!.id));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await frames();
    expect(chip()).toHaveFocus();
  });

  it('keeps the sheet on unavailable source and closes it once the passage is found', async () => {
    const draft = setup();
    const navigate = vi.fn().mockResolvedValueOnce(false).mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce(true);
    draft.registerNavigator(navigate);
    openSheet();
    const jump = screen.getByRole('button', { name: 'Show annotation 1 in conversation' });
    fireEvent.click(jump);
    await screen.findByText('The source passage is unavailable. Your annotation is retained.');
    fireEvent.click(jump);
    await screen.findByText('Could not return to the source passage. Your annotation is retained.');
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    fireEvent.click(jump);
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(navigate).toHaveBeenLastCalledWith(source, expect.any(AbortSignal));
    await frames();
    expect(chip()).toHaveFocus();
    expect(draft.getSnapshot()).toHaveLength(2);
  });

  it('closes both surfaces when the editor finds the passage', async () => {
    const draft = setup();
    draft.registerNavigator(() => true);
    openSheet();
    fireEvent.click(row(2));
    fireEvent.click(screen.getByRole('button', { name: /Show in conversation/ }));
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await frames();
    expect(chip()).toHaveFocus();
  });

  it('aborts a pending jump when the sheet is dismissed', async () => {
    const draft = setup();
    let signal!: AbortSignal;
    let resolve!: (found: boolean) => void;
    draft.registerNavigator((_source, next) => { signal = next; return new Promise(done => { resolve = done; }); });
    const sheet = openSheet();
    fireEvent.click(screen.getByRole('button', { name: 'Show annotation 1 in conversation' }));
    fireEvent.keyDown(sheet, { key: 'Escape' });
    expect(signal.aborted).toBe(true);
    openSheet();
    await act(async () => resolve(true));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('inspects in-flight rows without editing or removing them, and holds their place on acceptance', async () => {
    const draft = setup();
    let submission!: ReturnType<AnnotationDraft['beginSubmission']>;
    act(() => { submission = draft.beginSubmission(); });
    act(() => draft.add({ source, body: 'Later comment' }));
    const sheet = openSheet();
    const inspect = screen.getByRole('button', { name: 'Inspect annotation 1' });
    expect(inspect).toHaveTextContent('Sending…');
    expect(screen.getByRole('button', { name: 'Remove annotation 1' })).toHaveAttribute('aria-disabled', 'true');
    fireEvent.click(screen.getByRole('button', { name: 'Remove annotation 1' }));
    expect(draft.getSnapshot()).toHaveLength(3);
    fireEvent.click(inspect);
    expect(screen.getByRole('dialog')).toHaveTextContent(source.quote);
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Delete annotation' })).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    await frames();
    expect(screen.getByRole('button', { name: 'Inspect annotation 1' })).toHaveFocus();
    expect(sheet).not.toBeInTheDocument();
    act(() => draft.finishSubmission(submission, true));
    const rows = [...document.querySelectorAll('.annotation-sheet-row')];
    expect(rows.map(item => item.textContent)).toEqual(['1No longer attached', '2No longer attached', expect.stringContaining('Later comment')]);
    expect(row(3)).toHaveFocus();
  });

  it('unlocks rejected rows and holds the sheet when the last batch is accepted', async () => {
    const draft = setup();
    let submission!: ReturnType<AnnotationDraft['beginSubmission']>;
    act(() => { submission = draft.beginSubmission(); });
    openSheet();
    act(() => draft.finishSubmission(submission, false));
    expect(row(1)).toBeInTheDocument();
    act(() => { submission = draft.beginSubmission(); });
    act(() => draft.finishSubmission(submission, true));
    expect(screen.getByRole('dialog')).toHaveTextContent('No notes attached');
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    await frames();
    expect(screen.getByRole('textbox', { name: 'Message' })).toHaveFocus();
  });

  it.each([1, 2, 3])('a repeated click on Remove for row %i deletes only that note', number => {
    const draft = setup();
    act(() => draft.add({ source, body: 'Third comment' }));
    openSheet();
    const before = [...document.querySelectorAll('.annotation-sheet-row')];
    const remove = screen.getByRole('button', { name: `Remove annotation ${number}` });
    fireEvent.click(remove, { detail: 1 });
    const after = [...document.querySelectorAll('.annotation-sheet-row')];
    expect(after).toHaveLength(before.length);
    const gone = after[number - 1]!;
    expect(gone).toHaveTextContent(`${number}Removed`);
    expect(gone.querySelector('button')).toBeNull();
    fireEvent.click(gone, { detail: 2 });
    expect(draft.getSnapshot().map(item => item.number)).toEqual([1, 2, 3].filter(item => item !== number));
  });

  it.each([1, 2])('guards Delete against taps repeated from the row (click detail %i)', detail => {
    const draft = new AnnotationDraftStore().forScope('a');
    draft.add({ source, body: 'Only comment' });
    render(<Harness draft={draft} />);
    const tap = (element: Element, clientX: number) => {
      fireEvent.pointerDown(element, { clientX, clientY: 600 });
      fireEvent.click(element, { clientX, clientY: 600, detail });
    };
    const remove = () => screen.getByRole('button', { name: 'Delete annotation' });
    openSheet();
    tap(row(1), 40);
    for (let repeat = 0; repeat < 3; repeat++) tap(remove(), 40);
    expect(draft.getSnapshot()).toHaveLength(1);
    tap(remove(), 120);
    expect(draft.getSnapshot()).toHaveLength(0);
  });

  it('guards Remove against a tap repeated from the editor, but not a deliberate tap elsewhere or the keyboard', () => {
    const draft = setup();
    const at = (element: Element, x: number, y: number) => {
      fireEvent.pointerDown(element, { clientX: x, clientY: y });
      fireEvent.click(element, { clientX: x, clientY: y, detail: 1 });
    };
    openSheet();
    at(row(1), 40, 300);
    at(screen.getByRole('button', { name: 'Done' }), 340, 680);
    at(screen.getByRole('button', { name: 'Remove annotation 2' }), 344, 684);
    expect(draft.getSnapshot()).toHaveLength(2);
    fireEvent.click(screen.getByRole('button', { name: 'Remove annotation 2' }), { clientX: 340, clientY: 680, detail: 1 });
    expect(draft.getSnapshot()).toHaveLength(2);
    fireEvent.pointerDown(row(1), { clientX: 40, clientY: 300 });
    at(screen.getByRole('button', { name: 'Remove annotation 2' }), 340, 680);
    expect(draft.getSnapshot()).toHaveLength(1);
    at(row(1), 40, 300);
    at(screen.getByRole('button', { name: 'Done' }), 340, 680);
    fireEvent.keyDown(row(1), { key: 'Tab' });
    fireEvent.click(screen.getByRole('button', { name: 'Remove annotation 1' }), { clientX: 340, clientY: 680, detail: 1 });
    expect(draft.getSnapshot()).toHaveLength(0);
  });

  it('emphasizes the focused row, the edited note, and the passage just jumped to until the chip loses focus', async () => {
    const draft = setup();
    draft.registerNavigator(() => true);
    const emphasized = () => screen.getByTestId('emphasized');
    expect(emphasized()).toHaveTextContent('none');
    openSheet();
    expect(emphasized()).toHaveTextContent('1');
    act(() => row(2).focus());
    expect(emphasized()).toHaveTextContent('2');
    fireEvent.click(row(2));
    expect(emphasized()).toHaveTextContent('2');
    fireEvent.click(screen.getByRole('button', { name: /Show in conversation/ }));
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await frames();
    expect(chip()).toHaveFocus();
    expect(emphasized()).toHaveTextContent('2');
    act(() => chip().blur());
    expect(emphasized()).toHaveTextContent('none');
  });

  it('locks removal but not inspection when the composer is read-only', () => {
    const draft = new AnnotationDraftStore().forScope('a');
    draft.add({ source, body: 'Read only' });
    render(<DraftAnnotationCards draft={draft} annotations={draft.getSnapshot()} disabled />);
    openSheet();
    fireEvent.click(screen.getByRole('button', { name: 'Remove annotation 1' }));
    expect(draft.getSnapshot()).toHaveLength(1);
    fireEvent.click(row(1));
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toBeDisabled();
  });

  it('closes the sheet when the composer switches to another draft', () => {
    const store = new AnnotationDraftStore();
    const [first, second] = [store.forScope('a'), store.forScope('b')];
    first.add({ source, body: 'First draft' });
    second.add({ source, body: 'Second draft' });
    const view = render(<Harness draft={first} />);
    openSheet();
    view.rerender(<Harness draft={second} />);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('counts rows hidden above and below the scrolling list', async () => {
    setup();
    let scrolled = 0;
    const rect = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      const index = [...document.querySelectorAll('.annotation-sheet-row')].indexOf(this);
      return index < 0 ? new DOMRect(0, 0, 390, 60) : new DOMRect(0, index * 60 - scrolled, 390, 60);
    });
    try {
      const sheet = openSheet();
      expect(sheet).toHaveTextContent('1 more below ↓');
      scrolled = 60;
      fireEvent.scroll(sheet.querySelector('.annotation-sheet-scroller')!);
      expect(sheet).toHaveTextContent('↑ 1 above');
      expect(sheet).not.toHaveTextContent('more below');
    } finally {
      rect.mockRestore();
    }
  });
});

describe('crossing the compact boundary', () => {
  let compact = false;
  const listeners = new Set<(event: MediaQueryListEvent) => void>();
  beforeEach(() => {
    vi.spyOn(window, 'matchMedia').mockImplementation(query => ({
      get matches() { return query === '(max-width: 1024px)' && compact; },
      media: query,
      addEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) => listeners.add(listener),
      removeEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) => listeners.delete(listener),
    }) as unknown as MediaQueryList);
  });
  afterEach(() => vi.restoreAllMocks());
  const start = (width: number) => { compact = width <= 1024; };
  const cross = async (width: number) => {
    start(width);
    act(() => listeners.forEach(listener => listener({ matches: compact } as MediaQueryListEvent)));
    await frames();
  };

  it.each([[390, 1440], [1440, 390]])('keeps the editor open with focus from %ipx to %ipx', async (from, to) => {
    start(from);
    const draft = setup();
    if (from < 1025) openSheet();
    fireEvent.click(row(2));
    const editor = screen.getByRole('textbox', { name: 'Annotation 2 comment' });
    await frames();
    await cross(to);
    expect(screen.getByRole('textbox', { name: 'Annotation 2 comment' })).toBe(editor);
    expect(editor).toHaveFocus();
    fireEvent.change(editor, { target: { value: 'Still editing' } });
    expect(draft.getSnapshot()[1]!.body).toBe('Still editing');
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    await frames();
    expect(row(2)).toHaveFocus();
    expect(screen.queryByRole('dialog') !== null).toBe(to < 1025);
  });

  it('moves focus from a sheet row to its strip', async () => {
    start(390);
    setup();
    openSheet();
    act(() => row(2).focus());
    await cross(1440);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(row(2)).toHaveFocus();
    await cross(390);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(chip()).toHaveFocus();
  });

  it('moves focus between a strip and the chip', async () => {
    start(1440);
    setup();
    act(() => row(2).focus());
    await cross(390);
    expect(chip()).toHaveFocus();
    await cross(1440);
    expect(row(2)).toHaveFocus();
  });

  it('does not take focus it did not have', async () => {
    start(1440);
    setup();
    act(() => screen.getByRole('textbox', { name: 'Message' }).focus());
    await cross(390);
    expect(screen.getByRole('textbox', { name: 'Message' })).toHaveFocus();
    act(() => screen.getByRole('textbox', { name: 'Message' }).blur());
    await cross(1440);
    expect(document.body).toHaveFocus();
  });
});
