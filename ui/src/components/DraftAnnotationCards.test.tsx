import { useLayoutEffect, useState, useSyncExternalStore } from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AnnotationDraftStore, type AnnotationDraft, type DraftAnnotation } from '../conversation/AnnotationDraftStore';
import { ConversationMarginSlotProvider, usePublishConversationMarginSlot, type ConversationMarginSlot } from '../contexts/ConversationMarginSlotContext';
import { FocusScopeProvider, useFocusScope } from '../hooks/useFocusScope';
import { setTestViewportWidth } from '../testFixtures/viewport';
vi.mock('./AnnotationSourceMarkers', () => ({
  AnnotationSourceMarkers: ({ annotations, emphasizedIds, numbers }: { annotations: readonly DraftAnnotation[]; emphasizedIds: readonly string[]; numbers: string }) =>
    <div data-testid="emphasized" data-numbers={numbers}>{annotations.filter(item => emphasizedIds.includes(item.id)).map(item => item.number).join(',') || 'none'}</div>,
}));

// Numbers whose passages are unrendered: no card or marker, and out of view.
const unrendered = new Set<number>();
vi.mock('./useAnnotationPlacement', async importOriginal => ({
  ...await importOriginal<typeof import('./useAnnotationPlacement')>(),
  useAnnotationPlacement: (annotations: readonly DraftAnnotation[], slot: ConversationMarginSlot, enabled: boolean) => {
    if (!enabled) return { items: [], outOfView: 0 };
    const rendered = annotations.filter(item => !unrendered.has(item.number));
    const lines = new Map<string, DraftAnnotation[]>();
    for (const item of rendered) {
      const line = slot?.kind === 'gutter' ? item.source.quote : item.id;
      lines.set(line, [...lines.get(line) ?? [], item]);
    }
    const items = slot ? [...lines.values()].map((own, index) => ({ ids: own.map(item => item.id), number: own[0]!.number, top: index * 68, height: 60 })) : [];
    return { items, outOfView: annotations.length - rendered.length };
  },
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
    expect(screen.queryByRole('button', { name: /annotation/i })).not.toBeInTheDocument();
    act(() => draft.remove(draft.getSnapshot()[0]!.id));
    expect(chip()).toHaveTextContent('1 note attached');
  });

  it.each([[1024, 'filled'], [1025, 'faint']])('at %ipx, the source numbers are %s', (width, numbers) => {
    setTestViewportWidth(width);
    setup();
    expect(screen.getByTestId('emphasized')).toHaveAttribute('data-numbers', numbers);
    expect(chip().closest('.is-faint') === null).toBe(width <= 1024);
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


type Kind = 'cards' | 'gutter' | null;
let publish!: (kind: Kind) => void;
let remountSlot!: () => void;

/** Mirrors ConversationNavStack: the slot's element lives in the transcript, so
 *  it can leave the document before the composer learns that it has. */
function Page({ draft, initial }: { draft: AnnotationDraft; initial: Kind }) {
  const [kind, setKind] = useState<Kind>(initial);
  const [element, setElement] = useState<HTMLElement | null>(null);
  const publishSlot = usePublishConversationMarginSlot()!;
  const [generation, setGeneration] = useState(0);
  useLayoutEffect(() => { publish = setKind; remountSlot = () => setGeneration(value => value + 1); }, []);
  useLayoutEffect(() => { publishSlot(kind && element ? { kind, element } : null); }, [publishSlot, kind, element]);
  const annotations = useSyncExternalStore(draft.subscribe, draft.getSnapshot);
  return <>
    <div id="messages" tabIndex={0} aria-label="Transcript"><p>prose</p>{kind && <div key={`${kind}${generation}`} ref={setElement} data-testid="slot" />}</div>
    <button type="button">Elsewhere</button>
    <textarea id="message-input" aria-label="Message" />
    <DraftAnnotationCards draft={draft} annotations={annotations} disabled={false} />
  </>;
}

const QUOTES = ['first line', 'first line', 'second line'];
function desktop(kind: Kind, count = 3) {
  const draft = new AnnotationDraftStore().forScope('a');
  for (let index = 0; index < count; index++) draft.add({ source: { ...source, quote: QUOTES[index]! }, body: `Comment ${index + 1}` });
  render(<ConversationMarginSlotProvider><Page draft={draft} initial={kind} /></ConversationMarginSlotProvider>);
  return draft;
}
const marker = (numbers: string) => screen.getByRole('button', { name: `Annotation${numbers.includes(',') ? 's' : ''} ${numbers}` });
const popover = () => document.querySelector<HTMLElement>('.annotation-popover');
const popoverRow = (number: number) => [...document.querySelectorAll<HTMLElement>('.annotation-popover-row')].find(item => item.getAttribute('aria-label')!.endsWith(` ${number}`))!;
const done = async () => { fireEvent.click(screen.getByRole('button', { name: 'Done' })); await frames(); };
const remove = async () => { fireEvent.click(screen.getByRole('button', { name: 'Delete annotation' })); await frames(); };
const emphasized = () => screen.getByTestId('emphasized');
const desktopChip = () => document.querySelector<HTMLElement>('.draft-annotation-chip')!;
const message = () => screen.getByRole('textbox', { name: 'Message' });
const visibly = (element: HTMLElement) => {
  const matches = HTMLElement.prototype.matches;
  vi.spyOn(element, 'matches').mockImplementation(function (this: HTMLElement, selector: string) {
    return selector === ':focus-visible' || matches.call(this, selector);
  });
  act(() => element.focus());
};

describe('desktop presentations', () => {
  beforeEach(() => {
    setTestViewportWidth(1440);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(() => new DOMRect(0, 0, 100, 100));
  });
  afterEach(() => { setTestViewportWidth(1024); unrendered.clear(); vi.restoreAllMocks(); });

  it.each([['cards', 3, 'faint'], ['gutter', 2, 'none'], [null, 0, 'faint']] as const)('%s shows %i margin items as direct children of the slot and %s source numbers', (kind, items, numbers) => {
    desktop(kind);
    expect(screen.queryByTestId('slot')?.querySelectorAll(':scope > .annotation-margin-item').length ?? 0).toBe(items);
    expect(document.querySelectorAll('.annotation-margin-item')).toHaveLength(items);
    expect(emphasized()).toHaveAttribute('data-numbers', numbers);
    expect(desktopChip()).toHaveTextContent(/^3 notes attached$/);
  });

  it.each(['cards', 'gutter', null] as const)('%s counts notes out of view on the chip and keeps them reachable', async kind => {
    unrendered.add(3);
    desktop(kind);
    expect(desktopChip()).toHaveTextContent(/^3 notes attached · 1 out of view$/);
    fireEvent.click(desktopChip());
    expect(screen.getByRole('dialog', { name: 'Attached notes' })).toBeInTheDocument();
    await frames();
    expect(screen.getByRole('dialog', { name: 'Attached notes' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Show annotation 3 in conversation' })).toBeInTheDocument();
  });

  it('keeps a removed note\'s number unused and removes its item with it', () => {
    const draft = desktop('cards');
    act(() => draft.remove(draft.getSnapshot()[1]!.id));
    act(() => draft.add({ source, body: 'Fourth' }));
    expect([...document.querySelectorAll('.annotation-card-number')].map(item => item.textContent)).toEqual(['1', '3', '4']);
  });

  it('describes a card with its excerpt, comment and state without printing the excerpt', () => {
    const draft = desktop('cards', 1);
    expect(row(1)).toHaveAccessibleDescription('“first line” Comment 1');
    expect(row(1).querySelector('.annotation-card-text')).toHaveTextContent(/^Comment 1$/);
    act(() => { draft.beginSubmission(); });
    const inspect = screen.getByRole('button', { name: 'Inspect annotation 1' });
    expect(inspect).toHaveAccessibleDescription('“first line” Comment 1 Sending…');
    expect(inspect.querySelector('.annotation-card-text')).toHaveTextContent('Sending…');
  });

  it.each(['Done', 'Escape', 'backdrop'])('a card opens the editor and %s returns to it', async how => {
    const draft = desktop('cards');
    fireEvent.click(row(2));
    const editor = screen.getByRole('textbox', { name: 'Annotation 2 comment' });
    expect(editor).toHaveFocus();
    expect(emphasized()).toHaveTextContent(/^2$/);
    fireEvent.change(editor, { target: { value: 'Tweak' } });
    if (how === 'Done') fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    else if (how === 'Escape') fireEvent.keyDown(editor, { key: 'Escape' });
    else fireEvent.mouseDown(screen.getByRole('dialog'));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await frames();
    expect(row(2)).toHaveFocus();
    expect(draft.getSnapshot()[1]!.body).toBe('Tweak');
  });

  it.each([[1, 2], [2, 3], [3, 2]])('deleting %i from its card focuses %i', async (number, next) => {
    desktop('cards');
    fireEvent.click(row(number));
    await remove();
    expect(row(next)).toHaveFocus();
  });

  it.each([[1, '2'], [2, '3'], [3, '1, 2']])('deleting %i from the popover focuses the marker that owns its neighbor', async (number, next) => {
    const draft = desktop('gutter');
    fireEvent.click(marker(number === 3 ? '3' : '1, 2'));
    fireEvent.click(popoverRow(number));
    await remove();
    expect(draft.getSnapshot()).toHaveLength(2);
    expect(marker(next)).toHaveFocus();
    expect(popover()).toBeNull();
  });

  it('deleting falls back to the chip when the neighbor has no item, and to the composer when none remain', async () => {
    unrendered.add(2);
    const draft = desktop('cards', 2);
    fireEvent.click(row(1));
    await remove();
    expect(desktopChip()).toHaveFocus();
    act(() => draft.remove(draft.getSnapshot()[0]!.id));
    await frames();
    expect(message()).toHaveFocus();
  });

  it('deleting the only note from its card focuses the composer', async () => {
    desktop('cards', 1);
    fireEvent.click(row(1));
    await remove();
    expect(message()).toHaveFocus();
  });

  it.each([['Done', done], ['Delete', remove]] as const)('%s in an editor opened from the sheet returns to the sheet', async (how, close) => {
    desktop('cards');
    fireEvent.click(desktopChip());
    const sheetRow = (number: number) => document.querySelector<HTMLElement>(`.annotation-sheet [aria-label="Edit annotation ${number}"]`)!;
    fireEvent.click(sheetRow(2));
    await close();
    expect(sheetRow(how === 'Done' ? 2 : 3)).toHaveFocus();
    fireEvent.keyDown(sheetRow(1), { key: 'Escape' });
    await frames();
    expect(desktopChip()).toHaveFocus();
  });

  it('emphasizes a hovered item, a visibly focused item and a hovered sheet row, but not a clicked one', () => {
    desktop('cards');
    fireEvent.pointerEnter(row(2), { pointerType: 'mouse' });
    expect(emphasized()).toHaveTextContent(/^2$/);
    expect(row(2)).toHaveClass('is-emphasized');
    fireEvent.pointerLeave(row(2));
    expect(emphasized()).toHaveTextContent('none');
    fireEvent.pointerEnter(row(2), { pointerType: 'touch' });
    expect(emphasized()).toHaveTextContent('none');
    visibly(row(3));
    expect(emphasized()).toHaveTextContent(/^3$/);
    act(() => row(3).blur());
    fireEvent.click(desktopChip());
    fireEvent.pointerEnter(document.querySelectorAll('.annotation-sheet-row')[1]!);
    expect(emphasized()).toHaveTextContent(/^2$/);
  });

  it('emphasizes every note of a hovered marker', () => {
    desktop('gutter');
    fireEvent.pointerEnter(marker('1, 2'), { pointerType: 'mouse' });
    expect(emphasized()).toHaveTextContent('1,2');
  });

  it('does not keep emphasis for an item that unmounts under the pointer', () => {
    const draft = desktop('cards');
    fireEvent.pointerEnter(row(1), { pointerType: 'mouse' });
    unrendered.add(1);
    act(() => draft.edit(draft.getSnapshot()[2]!.id, 'x'));
    unrendered.clear();
    act(() => draft.edit(draft.getSnapshot()[2]!.id, 'y'));
    expect(emphasized()).toHaveTextContent('none');
  });

  it.each(['cards', 'gutter', null] as const)('with %s, a jump closes the modal only when found, focuses the chip and emphasizes the passage until it blurs', async kind => {
    const draft = desktop(kind);
    draft.registerNavigator(vi.fn().mockResolvedValueOnce(false).mockResolvedValue(true));
    fireEvent.click(desktopChip());
    const jump = () => screen.getByRole('button', { name: 'Show annotation 3 in conversation' });
    fireEvent.click(jump());
    await screen.findByText('The source passage is unavailable. Your annotation is retained.');
    fireEvent.click(jump());
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await frames();
    expect(desktopChip()).toHaveFocus();
    expect(emphasized()).toHaveTextContent(/^3$/);
    act(() => desktopChip().blur());
    expect(emphasized()).toHaveTextContent('none');
  });

  it('a jump from a card\'s editor focuses the chip', async () => {
    const draft = desktop('cards');
    draft.registerNavigator(() => true);
    fireEvent.click(row(1));
    fireEvent.click(screen.getByRole('button', { name: /Show in conversation/ }));
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await frames();
    expect(desktopChip()).toHaveFocus();
  });

  it.each(['cards', 'gutter'] as const)('%s inspect in-flight notes read-only and close on acceptance', async kind => {
    const draft = desktop(kind, 1);
    let submission!: ReturnType<AnnotationDraft['beginSubmission']>;
    act(() => { submission = draft.beginSubmission(); });
    if (kind === 'gutter') { fireEvent.click(marker('1')); expect(popover()).toHaveTextContent('Sending…'); fireEvent.click(popoverRow(1)); }
    else fireEvent.click(screen.getByRole('button', { name: 'Inspect annotation 1' }));
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Delete annotation' })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Show in conversation/ })).toBeEnabled();
    act(() => draft.finishSubmission(submission, true));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await frames();
    expect(message()).toHaveFocus();
  });

  it.each([[true, 'the composer'], [false, 'the chip']])('a focused note accepted as the only one (%s) moves focus to %s', async only => {
    const draft = desktop('cards', 1);
    let submission!: ReturnType<AnnotationDraft['beginSubmission']>;
    act(() => { submission = draft.beginSubmission(); });
    if (!only) act(() => draft.add({ source, body: 'Later' }));
    act(() => screen.getByRole('button', { name: 'Inspect annotation 1' }).focus());
    act(() => draft.finishSubmission(submission, true));
    await frames();
    expect(only ? message() : desktopChip()).toHaveFocus();
  });

  it.each(['cards', 'gutter'] as const)('moves focus to the chip when a focused item in %s unmounts, and takes none it did not have', async kind => {
    const draft = desktop(kind);
    const touch = () => act(() => draft.edit(draft.getSnapshot()[0]!.id, `${Math.random()}`));
    act(() => (kind === 'cards' ? row(3) : marker('3')).focus());
    unrendered.add(3);
    touch();
    await frames();
    expect(desktopChip()).toHaveFocus();
    unrendered.clear();
    touch();
    act(() => message().focus());
    unrendered.add(3);
    touch();
    await frames();
    expect(message()).toHaveFocus();
  });

  it('follows a note into its new marker when the marker it was focused through is rebuilt', async () => {
    const draft = desktop('gutter');
    act(() => marker('1, 2').focus());
    act(() => draft.remove(draft.getSnapshot()[0]!.id));
    await frames();
    expect(marker('2')).toHaveFocus();
  });

  it('guards Delete and Remove against taps repeated from the swap between sheet and editor', () => {
    const draft = desktop('cards', 1);
    const tap = (element: Element, clientX: number) => {
      fireEvent.pointerDown(element, { clientX, clientY: 400 });
      fireEvent.click(element, { clientX, clientY: 400, detail: 1 });
    };
    fireEvent.click(desktopChip());
    tap(document.querySelector('.annotation-sheet-edit')!, 40);
    tap(screen.getByRole('button', { name: 'Delete annotation' }), 42);
    expect(draft.getSnapshot()).toHaveLength(1);
    tap(screen.getByRole('button', { name: 'Done' }), 300);
    tap(screen.getByRole('button', { name: 'Remove annotation 1' }), 302);
    expect(draft.getSnapshot()).toHaveLength(1);
    tap(screen.getByRole('button', { name: 'Remove annotation 1' }), 400);
    expect(draft.getSnapshot()).toHaveLength(0);
  });
});

describe('gutter popover', () => {
  beforeEach(() => {
    setTestViewportWidth(1440);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(() => new DOMRect(0, 0, 100, 100));
  });
  afterEach(() => { setTestViewportWidth(1024); unrendered.clear(); vi.restoreAllMocks(); });
  const press = async (element: Element, focus?: HTMLElement) => {
    fireEvent.pointerDown(element, { pointerType: 'mouse', button: 0 });
    if (focus) act(() => focus.focus());
    fireEvent.pointerUp(element);
    await frames();
  };

  it('opens for one note too, focuses its first row, and lists number, excerpt and comment', () => {
    desktop('gutter');
    fireEvent.click(marker('3'));
    expect(popover()).toHaveTextContent('3“second line”Comment 3');
    expect(popoverRow(3)).toHaveFocus();
    expect(marker('3')).toHaveAttribute('aria-expanded', 'true');
  });

  it('a row opens the editor, which returns to the marker', async () => {
    desktop('gutter');
    fireEvent.click(marker('1, 2'));
    fireEvent.click(popoverRow(2));
    expect(popover()).toBeNull();
    expect(screen.getAllByRole('dialog')).toHaveLength(1);
    await done();
    expect(marker('1, 2')).toHaveFocus();
  });

  it('closes on Escape, and on a press on its marker, returning to the marker', async () => {
    desktop('gutter');
    fireEvent.click(marker('1, 2'));
    fireEvent.keyDown(popoverRow(1), { key: 'Escape' });
    expect(popover()).toBeNull();
    await frames();
    expect(marker('1, 2')).toHaveFocus();
    fireEvent.click(marker('1, 2'));
    fireEvent.pointerDown(marker('1, 2'));
    fireEvent.click(marker('1, 2'));
    expect(popover()).toBeNull();
    await frames();
    expect(marker('1, 2')).toHaveFocus();
  });

  it('returns focus to the marker after a press on prose, but not after one that focuses a control or selects text', async () => {
    desktop('gutter');
    const transcript = screen.getByLabelText('Transcript');
    const open = () => fireEvent.click(marker('3'));
    open();
    await press(screen.getByText('prose'), transcript);
    expect(popover()).toBeNull();
    expect(marker('3')).toHaveFocus();
    open();
    await press(message(), message());
    expect(popover()).toBeNull();
    expect(message()).toHaveFocus();
    open();
    vi.spyOn(window, 'getSelection').mockReturnValue({ isCollapsed: false } as Selection);
    await press(screen.getByText('prose'), transcript);
    expect(transcript).toHaveFocus();
  });

  it('keeps open on a press inside it, and replaces one popover with another', async () => {
    desktop('gutter');
    fireEvent.click(marker('3'));
    fireEvent.pointerDown(popoverRow(3));
    expect(popover()).not.toBeNull();
    await press(marker('1, 2'), marker('1, 2'));
    fireEvent.click(marker('1, 2'));
    expect(popover()).toHaveAccessibleName('Annotations 1, 2');
    expect(popoverRow(1)).toHaveFocus();
  });

  it('closes when its marker leaves the transcript viewport', () => {
    desktop('gutter');
    fireEvent.click(marker('3'));
    vi.mocked(HTMLElement.prototype.getBoundingClientRect).mockImplementation(function (this: HTMLElement) {
      return this.classList.contains('annotation-marker') ? new DOMRect(0, -200, 44, 44) : new DOMRect(0, 0, 100, 100);
    });
    act(() => { window.dispatchEvent(new Event('resize')); });
    return waitFor(() => expect(popover()).toBeNull());
  });

  it('closes when its marker is no longer placed, leaving focus on the chip', async () => {
    const draft = desktop('gutter');
    fireEvent.click(marker('3'));
    unrendered.add(3);
    act(() => draft.edit(draft.getSnapshot()[0]!.id, 'x'));
    expect(popover()).toBeNull();
    await frames();
    expect(desktopChip()).toHaveFocus();
  });

  it('gives Escape back to the popover after a surface opened over it', async () => {
    const { claimTopmostEscape } = await import('../hooks/topmostEscape');
    desktop('gutter');
    fireEvent.click(marker('3'));
    const railCard = vi.fn();
    const release = claimTopmostEscape(railCard);
    fireEvent.keyDown(popoverRow(3), { key: 'Escape' });
    expect(railCard).toHaveBeenCalledTimes(1);
    expect(popover()).not.toBeNull();
    release();
    fireEvent.keyDown(popoverRow(3), { key: 'Escape' });
    expect(popover()).toBeNull();
  });

  it('closes when a gutter slot is replaced by another, and moves its focus to the same marker', async () => {
    desktop('gutter');
    fireEvent.click(marker('3'));
    act(() => remountSlot());
    expect(popover()).toBeNull();
    await frames();
    expect(marker('3')).toHaveFocus();
  });

  it('closes without moving focus when another surface takes it', async () => {
    desktop('gutter');
    fireEvent.click(marker('3'));
    act(() => message().focus());
    expect(popover()).toBeNull();
    await frames();
    expect(message()).toHaveFocus();
    const { claimTopmostEscape } = await import('../hooks/topmostEscape');
    const below = vi.fn();
    const release = claimTopmostEscape(below);
    fireEvent.keyDown(message(), { key: 'Escape' });
    expect(below).toHaveBeenCalledTimes(1);
    release();
  });

  it('stays open while focus moves among its rows, its marker and the transcript', () => {
    desktop('gutter');
    fireEvent.click(marker('1, 2'));
    act(() => popoverRow(2).focus());
    act(() => marker('1, 2').focus());
    act(() => screen.getByLabelText('Transcript').focus());
    expect(popover()).not.toBeNull();
  });

  it('yields Escape while a focus scope opened after it is active, and takes it back afterwards', () => {
    const draft = new AnnotationDraftStore().forScope('a');
    draft.add({ source, body: 'Only' });
    let scopes!: ReturnType<typeof useFocusScope>;
    function Scopes() { scopes = useFocusScope(); return null; }
    render(<FocusScopeProvider><Scopes /><ConversationMarginSlotProvider><Page draft={draft} initial="gutter" /></ConversationMarginSlotProvider></FocusScopeProvider>);
    act(() => scopes.pushScope('reaction-pill'));
    fireEvent.click(marker('1'));
    act(() => scopes.pushScope('command-palette'));
    const palette = vi.fn();
    document.addEventListener('keydown', palette);
    fireEvent.keyDown(popoverRow(1), { key: 'Escape' });
    expect(palette).toHaveBeenCalledTimes(1);
    expect(popover()).not.toBeNull();
    act(() => scopes.popScope('command-palette'));
    fireEvent.keyDown(popoverRow(1), { key: 'Escape' });
    expect(popover()).toBeNull();
    expect(palette).toHaveBeenCalledTimes(1);
    document.removeEventListener('keydown', palette);
  });

  it('ignores a press while a surface above it is open', async () => {
    const draft = new AnnotationDraftStore().forScope('a');
    draft.add({ source, body: 'Only' });
    let scopes!: ReturnType<typeof useFocusScope>;
    function Scopes() { scopes = useFocusScope(); return null; }
    render(<FocusScopeProvider><Scopes /><ConversationMarginSlotProvider><Page draft={draft} initial="gutter" /></ConversationMarginSlotProvider></FocusScopeProvider>);
    fireEvent.click(marker('1'));
    act(() => scopes.pushScope('shortcut-help'));
    act(() => popoverRow(1).blur());
    await press(screen.getByText('prose'));
    expect(popover()).not.toBeNull();
    expect(document.body).toHaveFocus();
    act(() => scopes.popScope('shortcut-help'));
    await press(screen.getByText('prose'));
    expect(popover()).toBeNull();
    expect(marker('1')).toHaveFocus();
  });

  it('keeps its Escape when a scope beneath it goes and reveals another, but not when one returns above it', () => {
    const draft = new AnnotationDraftStore().forScope('a');
    draft.add({ source, body: 'Only' });
    let scopes!: ReturnType<typeof useFocusScope>;
    function Scopes() { scopes = useFocusScope(); return null; }
    render(<FocusScopeProvider><Scopes /><ConversationMarginSlotProvider><Page draft={draft} initial="gutter" /></ConversationMarginSlotProvider></FocusScopeProvider>);
    act(() => { scopes.pushScope('viewer'); scopes.pushScope('reaction-pill'); });
    fireEvent.click(marker('1'));
    act(() => scopes.popScope('reaction-pill'));
    act(() => scopes.pushScope('reaction-pill'));
    fireEvent.keyDown(popoverRow(1), { key: 'Escape' });
    expect(popover()).not.toBeNull();
    act(() => scopes.popScope('reaction-pill'));
    fireEvent.keyDown(popoverRow(1), { key: 'Escape' });
    expect(popover()).toBeNull();
  });

  it('leaves Escape to a dialog opened over a surface that had claimed it', async () => {
    const { claimTopmostEscape } = await import('../hooks/topmostEscape');
    desktop('cards');
    const railCard = vi.fn();
    const release = claimTopmostEscape(railCard);
    fireEvent.click(row(1));
    fireEvent.keyDown(screen.getByRole('textbox', { name: 'Annotation 1 comment' }), { key: 'Escape' });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(railCard).not.toHaveBeenCalled();
    release();
  });
});

describe('crossing between presentations', () => {
  let compact = false;
  const listeners = new Set<(event: MediaQueryListEvent) => void>();
  beforeEach(() => {
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(() => new DOMRect(0, 0, 100, 100));
    vi.spyOn(window, 'matchMedia').mockImplementation(query => ({
      get matches() { return query === '(max-width: 1024px)' && compact; },
      media: query,
      addEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) => listeners.add(listener),
      removeEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) => listeners.delete(listener),
    }) as unknown as MediaQueryList);
  });
  afterEach(() => { vi.restoreAllMocks(); compact = false; });
  type To = Kind | 'compact';
  const cross = async (to: To) => {
    compact = to === 'compact';
    act(() => {
      publish(to === 'compact' ? null : to);
      listeners.forEach(listener => listener({ matches: compact } as MediaQueryListEvent));
    });
    await frames();
  };
  const start = (from: To, count?: number) => {
    compact = from === 'compact';
    return desktop(from === 'compact' ? null : from, count);
  };
  const ALL: To[] = ['cards', 'gutter', null, 'compact'];
  const CROSSINGS = ALL.flatMap(from => ALL.filter(to => to !== from).map(to => [from, to] as const));
  const item = (to: To) => to === 'cards' ? row(2) : to === 'gutter' ? marker('1, 2') : desktopChip();

  it.each(CROSSINGS)('keeps the editor open with its focus from %s to %s, and returns to a target that exists', async (from, to) => {
    const draft = start(from);
    const origin = from === 'cards' ? 'margin' : from === 'gutter' ? 'popover' : 'sheet';
    if (origin === 'margin') fireEvent.click(row(2));
    else if (origin === 'popover') { fireEvent.click(marker('1, 2')); fireEvent.click(popoverRow(2)); }
    else { openSheet(); fireEvent.click(document.querySelector('.annotation-sheet [aria-label="Edit annotation 2"]')!); }
    const editor = screen.getByRole('textbox', { name: 'Annotation 2 comment' });
    await frames();
    await cross(to);
    expect(screen.getByRole('textbox', { name: 'Annotation 2 comment' })).toBe(editor);
    expect(editor).toHaveFocus();
    fireEvent.change(editor, { target: { value: 'Still editing' } });
    expect(draft.getSnapshot()[1]!.body).toBe('Still editing');
    await done();
    if (origin === 'sheet' || to === 'compact') expect(document.querySelector('.annotation-sheet [aria-label="Edit annotation 2"]')).toHaveFocus();
    else expect(item(to)).toHaveFocus();
  });

  it.each(CROSSINGS)('keeps the sheet open with its focus from %s to %s', async (from, to) => {
    start(from);
    fireEvent.click(desktopChip());
    const sheetRow = document.querySelector<HTMLElement>('.annotation-sheet [aria-label="Edit annotation 2"]')!;
    act(() => sheetRow.focus());
    await cross(to);
    expect(sheetRow).toBeInTheDocument();
    expect(sheetRow).toHaveFocus();
    fireEvent.keyDown(sheetRow, { key: 'Escape' });
    await frames();
    expect(desktopChip()).toHaveFocus();
  });

  it.each(CROSSINGS.filter(([from]) => from === 'cards' || from === 'gutter'))('moves focus on an item from %s to %s', async (from, to) => {
    start(from);
    act(() => item(from).focus());
    await cross(to);
    if (from === 'gutter' && to === 'cards') expect(row(1)).toHaveFocus();
    else expect(item(to)).toHaveFocus();
  });

  it.each(['cards', null, 'compact'] as const)('closes the popover from gutter to %s and moves its focus', async to => {
    start('gutter');
    fireEvent.click(marker('1, 2'));
    act(() => popoverRow(2).focus());
    await cross(to);
    expect(popover()).toBeNull();
    expect(item(to)).toHaveFocus();
  });

  it('settles on the new item when the slot is missing for one render', async () => {
    start('cards');
    act(() => row(2).focus());
    act(() => publish(null));
    expect(desktopChip()).not.toHaveFocus();
    act(() => publish('gutter'));
    await frames();
    expect(marker('1, 2')).toHaveFocus();
  });

  it.each(CROSSINGS)('keeps focus on the chip and takes none it did not have from %s to %s', async (from, to) => {
    start(from);
    act(() => desktopChip().focus());
    await cross(to);
    expect(desktopChip()).toHaveFocus();
    act(() => message().focus());
    await cross(from);
    expect(message()).toHaveFocus();
    act(() => message().blur());
    await cross(to);
    expect(document.body).toHaveFocus();
  });
});
