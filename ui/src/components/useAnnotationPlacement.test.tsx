import { act, cleanup, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { ConversationMarginSlot } from '../contexts/ConversationMarginSlotContext';
import { AnnotationDraftStore } from '../conversation/AnnotationDraftStore';
import { restoreReactionRange } from './reactionRange';
import { useAnnotationPlacement } from './useAnnotationPlacement';
import { watchTranscriptGeometry } from './watchTranscriptGeometry';

vi.mock('./reactionRange', () => ({ restoreReactionRange: vi.fn() }));

/** Document top and height of each passage's lines; absent when unrendered. */
let passages: Record<string, [top: number, height: number][] | undefined>;
let scrollTop = 0;
let block: HTMLElement;
let element: HTMLElement;

beforeEach(() => {
  scrollTop = 0;
  passages = {};
  document.body.innerHTML = '<div id="messages"><div class="virtual-transcript__inner"><div class="agent-text-block">text</div><div class="slot"></div></div></div>';
  block = document.querySelector('.agent-text-block')!;
  element = document.querySelector('.slot')!;
  // Viewport 100..600; the slot starts at the content's origin and is 2000 tall.
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    return this.id === 'messages' ? new DOMRect(0, 100, 800, 500) : new DOMRect(0, 100 - scrollTop, 800, 2000);
  });
  vi.mocked(restoreReactionRange).mockImplementation(source => {
    const lines = passages[source.quote];
    if (!lines) return null;
    const range = document.createRange();
    range.selectNodeContents(block);
    Object.defineProperty(range, 'getClientRects', { value: () => lines.map(([top, height]) => new DOMRect(20, 100 + top - scrollTop, 300, height)) });
    return range;
  });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); document.body.innerHTML = ''; });

function place(kind: 'cards' | 'gutter' | null, quotes: string[]) {
  const draft = new AnnotationDraftStore().forScope('a');
  for (const quote of quotes) draft.add({ source: { messageId: 'm', sequenceId: 1, quote }, body: '' });
  const slot: ConversationMarginSlot = kind ? { kind, element } : null;
  const hook = renderHook(({ annotations }) => useAnnotationPlacement(annotations, slot, true), { initialProps: { annotations: draft.getSnapshot() } });
  const numbers = () => hook.result.current.items.map(item => item.ids.map(id => draft.getSnapshot().findIndex(note => note.id === id) + 1).join());
  return { ...hook, draft, numbers };
}
const settle = () => act(async () => { await new Promise(requestAnimationFrame); await new Promise(requestAnimationFrame); });

it('places a card at its first line relative to the slot, at any scroll position', () => {
  passages = { a: [[250, 20], [270, 20]] };
  scrollTop = 130;
  const { result } = place('cards', ['a']);
  expect(result.current.items).toMatchObject([{ top: 250, height: 60 }]);
  expect(result.current.outOfView).toBe(0);
});

it('counts unrendered and off-screen passages as out of view; a partly visible one is in view', async () => {
  passages = { visible: [[10, 20]], tail: [[-200, 20], [-5, 20]], below: [[900, 20]] };
  const { result } = place('cards', ['visible', 'tail', 'below', 'unrendered']);
  expect(result.current.outOfView).toBe(2);
  expect(result.current.items).toHaveLength(3);
  scrollTop = 800;
  act(() => { document.getElementById('messages')!.dispatchEvent(new Event('scroll')); });
  await settle();
  expect(result.current.outOfView).toBe(3);
  expect(result.current.items).toHaveLength(3);
});

it('with no slot counts only passage visibility and places nothing', () => {
  passages = { a: [[10, 20]], b: [[900, 20]] };
  const { result } = place(null, ['a', 'b']);
  expect(result.current).toMatchObject({ items: [], outOfView: 1 });
});

it('gives each note its own card, but groups notes that begin on one line in the gutter', () => {
  passages = { a: [[10, 20]], b: [[11, 18]], c: [[60, 20]] };
  expect(place('cards', ['a', 'b', 'c']).numbers()).toEqual(['1', '2', '3']);
  cleanup();
  const gutter = place('gutter', ['a', 'c', 'b']);
  expect(gutter.numbers()).toEqual(['1,3', '2']);
  expect(gutter.result.current.items.map(item => item.height)).toEqual([44, 44]);
});

it('lists numbers at 18px each while they fit the viewport', () => {
  passages = { a: [[10, 20]] };
  expect(place('gutter', Array(27).fill('a')).result.current.items[0]!.height).toBe(27 * 18);
  cleanup();
  expect(place('gutter', Array(28).fill('a')).result.current.items[0]!.height).toBe(44);
});

it('counts a visible note whose card does not fit as out of view', () => {
  passages = { a: [[10, 20]] };
  vi.mocked(HTMLElement.prototype.getBoundingClientRect).mockImplementation(function (this: HTMLElement) {
    return this.id === 'messages' ? new DOMRect(0, 100, 800, 500) : new DOMRect(0, 100, 800, 130);
  });
  const { result, numbers } = place('cards', ['a', 'a', 'a']);
  expect(numbers()).toEqual(['1', '2']);
  expect(result.current.outOfView).toBe(1);
});

it('drops an item as soon as its annotation leaves, before anything is measured again', () => {
  passages = { a: [[10, 20]] };
  const { result, rerender, draft } = place('gutter', ['a', 'a']);
  vi.mocked(restoreReactionRange).mockReturnValue(null);
  const [first] = draft.getSnapshot();
  draft.remove(first!.id);
  rerender({ annotations: draft.getSnapshot() });
  expect(result.current.items.flatMap(item => item.ids)).not.toContain(first!.id);
});

it('shows nothing measured for another slot, not even for one render', () => {
  passages = { a: [[10, 20]] };
  const draft = new AnnotationDraftStore().forScope('a');
  draft.add({ source: { messageId: 'm', sequenceId: 1, quote: 'a' }, body: '' });
  const annotations = draft.getSnapshot();
  const renders: [string, number, number][] = [];
  const cards: ConversationMarginSlot = { kind: 'cards', element };
  const gutter: ConversationMarginSlot = { kind: 'gutter', element };
  const hook = renderHook(({ slot }: { slot: NonNullable<ConversationMarginSlot> }) => {
    const placement = useAnnotationPlacement(annotations, slot, true);
    renders.push([slot.kind, placement.items.length, placement.items[0]?.height ?? 0]);
    return placement;
  }, { initialProps: { slot: cards } });
  hook.rerender({ slot: gutter });
  expect(renders.find(([kind]) => kind === 'gutter')).toEqual(['gutter', 0, 0]);
  expect(renders.at(-1)).toEqual(['gutter', 1, 44]);
});

it('finds a passage once per pass, however many listeners ask for it', async () => {
  const source = { messageId: 'm', sequenceId: 1, quote: 'a' };
  passages = { a: [[10, 20]] };
  const stops = [1, 2, 3].map(() => watchTranscriptGeometry(resolve => { resolve(source); }));
  vi.mocked(restoreReactionRange).mockClear();
  act(() => { window.dispatchEvent(new Event('resize')); });
  await settle();
  expect(restoreReactionRange).toHaveBeenCalledTimes(1);
  stops.forEach(stop => stop());
  vi.mocked(restoreReactionRange).mockClear();
  act(() => { window.dispatchEvent(new Event('resize')); });
  await settle();
  expect(restoreReactionRange).not.toHaveBeenCalled();
});

it('follows a DOM change, keeping the same state when nothing moved', async () => {
  passages = { a: [[10, 20]] };
  const { result } = place('cards', ['a']);
  const before = result.current.items[0]!.top;
  passages = { a: [[40, 20]] };
  document.querySelector('.virtual-transcript__inner')!.prepend(document.createElement('p'));
  await settle();
  expect([before, result.current.items[0]!.top]).toEqual([10, 40]);
});
