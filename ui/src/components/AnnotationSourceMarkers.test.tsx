import { cleanup, render, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { AnnotationDraftStore } from '../conversation/AnnotationDraftStore';
import { AnnotationSourceMarkers } from './AnnotationSourceMarkers';
import { restoreReactionRange } from './reactionRange';

vi.mock('./reactionRange', () => ({ restoreReactionRange: vi.fn() }));

class FakeHighlight {
  priority = 0;
  ranges = new Set<Range>();
  add(range: Range) { this.ranges.add(range); }
  clear() { this.ranges.clear(); }
}
let registry: Map<string, FakeHighlight>;
let range: Range;
const draft = () => {
  const draft = new AnnotationDraftStore().forScope('a');
  for (const body of ['First', 'Second']) draft.add({ source: { messageId: 'answer', sequenceId: 2, quote: 'shared passage' }, body });
  return draft;
};

beforeEach(() => {
  registry = new Map();
  vi.stubGlobal('CSS', { highlights: registry });
  vi.stubGlobal('Highlight', FakeHighlight);
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 400, 500));
  range = document.createRange();
  const block = document.createElement('div');
  block.className = 'agent-text-block';
  block.textContent = 'shared passage';
  vi.spyOn(block, 'getBoundingClientRect').mockReturnValue(new DOMRect(20, 100, 360, 100));
  range.selectNodeContents(block);
  Object.defineProperty(range, 'getClientRects', { value: () => [new DOMRect(20, 100, 100, 20)] });
  vi.mocked(restoreReactionRange).mockReturnValue(range);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it('groups colliding source numbers and emphasizes only the chosen annotation', () => {
  const annotations = draft().getSnapshot();
  const view = render(<><div id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[]} numbers="faint" /></>);
  expect(document.querySelectorAll('.annotation-source-marker')).toHaveLength(1);
  expect(document.querySelector('.annotation-source-marker')).toHaveTextContent('12');
  expect(document.querySelector('.annotation-source-marker')).toHaveAttribute('title', 'Annotations 1, 2');
  view.rerender(<><div id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[annotations[1]!.id]} numbers="faint" /></>);
  expect(document.querySelector('.annotation-source-marker.is-emphasized')).toHaveTextContent('12');
  expect(document.querySelector('.annotation-source-number.is-emphasized')).toHaveTextContent(/^2$/);
  expect([...registry.get('phoenix-focused-annotation')!.ranges]).toEqual([range]);
  view.rerender(<><div id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[]} numbers="faint" /></>);
  expect(registry.get('phoenix-focused-annotation')!.ranges.size).toBe(0);
});

it('keeps mid-line selections in the gutter and groups different starts on one line', () => {
  const annotations = draft().getSnapshot();
  const middle = range.cloneRange();
  Object.defineProperty(middle, 'getClientRects', { value: () => [new DOMRect(100, 100, 60, 20)] });
  vi.mocked(restoreReactionRange).mockImplementation(source => source === annotations[1]!.source ? middle : range);
  render(<><div id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[annotations[1]!.id]} numbers="faint" /></>);
  const markers = document.querySelectorAll<HTMLElement>('.annotation-source-marker');
  expect(markers).toHaveLength(1);
  expect(markers[0]).toHaveTextContent('12');
  expect(Number.parseFloat(markers[0]!.style.left) + 18).toBeLessThan(20);
});

it('removes stale markers on source unmount and restores them after transcript replacement', async () => {
  const annotations = draft().getSnapshot();
  const view = render(<><div id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[]} numbers="faint" /></>);
  expect(document.querySelector('.annotation-source-marker')).toBeInTheDocument();
  vi.mocked(restoreReactionRange).mockReturnValue(null);
  view.rerender(<><div key="replacement" id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[]} numbers="faint" /></>);
  await waitFor(() => expect(document.querySelector('.annotation-source-marker')).not.toBeInTheDocument());
  vi.mocked(restoreReactionRange).mockReturnValue(range);
  document.getElementById('messages')!.append(document.createElement('p'));
  await waitFor(() => expect(document.querySelector('.annotation-source-marker')).toBeInTheDocument());
  view.unmount();
  expect(registry.has('phoenix-focused-annotation')).toBe(false);
});

it('lists every grouped number and emphasizes only the chosen one', () => {
  const annotations = draft().getSnapshot();
  render(<><div id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[annotations[1]!.id]} numbers="filled" /></>);
  const numbers = [...document.querySelectorAll('.annotation-source-number')];
  expect(numbers.map(number => number.textContent)).toEqual(['1', '2']);
  expect(numbers.map(number => number.classList.contains('is-emphasized'))).toEqual([false, true]);
});

it('separates listed groups and keeps their numbers inside the transcript', () => {
  const store = new AnnotationDraftStore().forScope('a');
  for (let index = 0; index < 5; index++) store.add({ source: { messageId: 'answer', sequenceId: 2, quote: `passage ${index}` }, body: '' });
  const annotations = store.getSnapshot();
  vi.mocked(restoreReactionRange).mockImplementation(source => {
    const clone = range.cloneRange();
    const top = ['passage 0', 'passage 1', 'passage 2'].includes(source.quote) ? 100 : source.quote === 'passage 3' ? 122 : 178;
    Object.defineProperty(clone, 'getClientRects', { value: () => [new DOMRect(20, top, 100, 20)] });
    return clone;
  });
  render(<><div id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[]} numbers="filled" /></>);
  const markers = [...document.querySelectorAll<HTMLElement>('.annotation-source-marker')];
  expect(markers.map(marker => [marker.textContent, Number.parseFloat(marker.style.top)])).toEqual([['123', 101], ['4', 157], ['5', 179]]);
});

it('shifts a listed group up when it would extend below the transcript', () => {
  const low = range.cloneRange();
  Object.defineProperty(low, 'getClientRects', { value: () => [new DOMRect(20, 180, 100, 20)] });
  vi.mocked(restoreReactionRange).mockReturnValue(low);
  render(<><div id="messages" /><AnnotationSourceMarkers annotations={draft().getSnapshot()} emphasizedIds={[]} numbers="filled" /></>);
  const marker = document.querySelector<HTMLElement>('.annotation-source-marker')!;
  expect([marker.textContent, Number.parseFloat(marker.style.top)]).toEqual(['12', 164]);
});

it.each([[8, 9], [40, 14]])('never places %i listed numbers above the transcript or past its bottom', (count, groups) => {
  // The fixture's transcript spans 100 to 200.
  const store = new AnnotationDraftStore().forScope('a');
  for (let index = 0; index < count; index++) store.add({ source: { messageId: 'answer', sequenceId: 2, quote: String(index % groups) }, body: '' });
  vi.mocked(restoreReactionRange).mockImplementation(source => {
    const clone = range.cloneRange();
    Object.defineProperty(clone, 'getClientRects', { value: () => [new DOMRect(20, 100 + Number(source.quote) * 5, 100, 20)] });
    return clone;
  });
  render(<><div id="messages" /><AnnotationSourceMarkers annotations={store.getSnapshot()} emphasizedIds={[]} numbers="filled" /></>);
  const boxes = [...document.querySelectorAll<HTMLElement>('.annotation-source-marker')].map(marker => ({ top: Number.parseFloat(marker.style.top), bottom: Number.parseFloat(marker.style.top) + Number.parseFloat(marker.style.height) }));
  expect(boxes.length).toBeGreaterThan(0);
  expect(Math.min(...boxes.map(box => box.top))).toBeGreaterThanOrEqual(100);
  expect(Math.max(...boxes.map(box => box.bottom))).toBeLessThanOrEqual(200.01);
  boxes.slice(1).forEach((box, index) => expect(box.top).toBeGreaterThanOrEqual(boxes[index]!.bottom));
  if (count === 8) expect(document.querySelectorAll('.annotation-source-number')).toHaveLength(8);
});

it('paints emphasis without numbers when the gutter shows them', () => {
  const annotations = draft().getSnapshot();
  render(<><div id="messages" /><AnnotationSourceMarkers annotations={annotations} emphasizedIds={[annotations[0]!.id]} numbers="none" /></>);
  expect(document.querySelector('.annotation-source-marker')).toBeNull();
  expect([...registry.get('phoenix-focused-annotation')!.ranges]).toEqual([range]);
});
