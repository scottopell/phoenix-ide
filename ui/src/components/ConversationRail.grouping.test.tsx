import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter, useLocation } from 'react-router-dom';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Chapter } from '../conversation/conversationChapters';
import type { ConversationHistoryBoundaryView } from '../generated/ConversationHistoryBoundaryView';
import { ViewJourneyLifecycle, defaultViewIdentity } from '../hooks/conversationViewLifecycle';
import { ViewJourneyReporter } from '../hooks/conversationViewTelemetry';
import { ConversationNavStack } from './ConversationNavStack';

const list = vi.hoisted(() => ({
  publish: null as ((chapters: Chapter[]) => void) | null,
  range: null as ((range: { startIndex: number; endIndex: number }) => void) | null,
  scroll: vi.fn(),
  mounts: 0,
}));
const env = vi.hoisted(() => ({ width: 1600 }));
vi.mock('./MessageList', async () => {
  const { forwardRef, useEffect, useImperativeHandle } = await import('react');
  return { MessageList: forwardRef(function MockList({ onChaptersChange, onVisibleRangeChange }: {
    onChaptersChange: (chapters: Chapter[]) => void;
    onVisibleRangeChange: (range: { startIndex: number; endIndex: number }) => void;
  }, ref) {
    list.publish = onChaptersChange;
    list.range = onVisibleRangeChange;
    useImperativeHandle(ref, () => ({ scrollToUnitIndex: list.scroll }));
    useEffect(() => { list.mounts += 1; }, []);
    return <div id="messages"><div data-render-unit-key="row"><article>Row</article></div></div>;
  }) };
});
vi.mock('../hooks/usePaneWidth', () => ({ usePaneWidth: () => env.width }));
vi.mock('../hooks/useMediaQuery', () => ({ useIsDesktop: () => true, useIsWideDesktop: () => true }));

/** `p*` prompt, anything else a reply; unit index is the position. */
const chapters = (ids: string[], offset = 0): Chapter[] => ids.map((id, index) => ({
  unitIndex: index + offset, sequenceId: index + 1, label: `text ${id}`,
  target: { kind: 'persisted', messageId: id, transcriptId: 't' },
  ...(id[0] === 'p' ? { kind: 'prompt', origin: { kind: 'user_api' } } : { kind: 'prose', followsUnlistedInput: false }),
}));
function Location() {
  const location = useLocation();
  return <output data-testid="location">{location.pathname + location.search + location.hash}</output>;
}
interface StackOptions { conversationId?: string; boundaries?: ConversationHistoryBoundaryView[]; onReady?: (count: number) => void }
const stack = ({ conversationId = 'A', boundaries, onReady }: StackOptions = {}) => (
  <MemoryRouter initialEntries={['/c/t']}>
    <ConversationNavStack
      messages={[]} pendingMessages={[]} streamingRequestId={null} convState={{ type: 'idle' }} conversationId={conversationId}
      onRetry={vi.fn()} onOpenFile={undefined} onViewChaptersReady={onReady} {...(boundaries ? { historyBoundaries: boundaries } : {})}
      transcriptPositioning={{ kind: 'idle', view: { conversationId: 't', generation: 1, transcriptGeneration: 1 } }}
    />
    <Location />
  </MemoryRouter>
);
const trail = () => document.querySelector<HTMLElement>('#conversation-nav-trail')!;
const rows = () => Array.from(trail().children, (row) => row.textContent!);
const row = (id: string) => trail().querySelector<HTMLElement>(`[data-row-key="${id}"]`)!;
const count = (index = 0) => Array.from(trail().querySelectorAll<HTMLElement>('.conversation-rail__earlier'))[index]!;
const publish = (ids: string[]) => act(() => list.publish!(chapters(ids)));
const spy = (index: number) => act(() => list.range!({ startIndex: index, endIndex: index }));
const start = (ids: string[], options?: StackOptions) => {
  const view = render(stack(options));
  publish(ids);
  return view;
};

beforeEach(() => { env.width = 1600; list.mounts = 0; list.scroll.mockClear(); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe('count row', () => {
  it('discloses earlier replies in order and keeps the latest reply node', () => {
    start(['p1', 'r1', 'r2', 'r3']);
    expect(rows()).toEqual(['text p1', '2 earlier', 'text r3']);
    expect(count()).toHaveAccessibleName('2 earlier replies');
    expect(count()).toHaveAttribute('aria-expanded', 'false');
    expect(count()).not.toHaveClass('conversation-nav-item');
    const latest = row('r3');
    const button = count();
    fireEvent.click(button);
    expect(rows()).toEqual(['text p1', '2 earlier', 'text r1', 'text r2', 'text r3']);
    expect(count()).toBe(button);
    expect(button).toHaveAttribute('aria-expanded', 'true');
    expect(row('r3')).toBe(latest);
    fireEvent.click(button);
    expect(rows()).toEqual(['text p1', '2 earlier', 'text r3']);
  });

  it('names a single earlier reply in the singular and is a native keyboard control', () => {
    start(['p1', 'r1', 'r2']);
    expect(count()).toHaveAccessibleName('1 earlier reply');
    expect(count().tagName).toBe('BUTTON');
    expect(count()).not.toHaveAttribute('tabindex', '-1');
  });

  it('tabs through prompt, count row, earlier replies and latest reply', () => {
    start(['p1', 'r1', 'r2', 'r3', 'p2']);
    fireEvent.click(count());
    const focusable = Array.from(trail().querySelectorAll<HTMLElement>('button, [tabindex="0"]'), (element) => element.textContent!);
    expect(focusable).toEqual(['text p1', '2 earlier', 'text r1', 'text r2', 'text r3', 'text p2']);
  });

  it('moves nothing but itself when toggled', () => {
    start(['p1', 'r1', 'r2', 'r3']);
    spy(1);
    trail().scrollTop = 17;
    fireEvent.click(count());
    expect(trail().scrollTop).toBe(17);
    fireEvent.click(count());
    expect(trail().scrollTop).toBe(17);
    expect(screen.getByTestId('location')).toHaveTextContent(/^\/c\/t$/);
    expect(list.scroll).not.toHaveBeenCalled();
    expect(list.mounts).toBe(1);
  });

  it('is absent from the strip, which lists every chapter', () => {
    env.width = 700;
    start(['p1', 'r1', 'r2', 'r3']);
    expect(document.querySelector('.conversation-rail__earlier')).toBeNull();
    expect(screen.getAllByRole('button')).toHaveLength(4);
  });

  it.each(['loaded', 'unloaded'] as const)('ends a group at a %s context boundary', (state) => {
    const boundary = { message_id: 'b', predecessor_transcript_row_id: 't', successor_transcript_row_id: 'u', represented_successor_opening_message_id: null, segment_ordinal: 0 };
    render(stack({ boundaries: [boundary] }));
    const replies = chapters(['r1', 'r2', 'r3', 'r4']).map((chapter, index): Chapter =>
      chapter.kind === 'prose' ? { ...chapter, target: { ...chapter.target, transcriptId: index < 2 ? 't' : 'u' } } : chapter);
    const loaded: Chapter = { kind: 'boundary', messageId: 'b', transcriptId: 't', unitIndex: 9, label: 'Context boundary', sequenceId: 9 };
    act(() => list.publish!(state === 'loaded' ? [...replies.slice(0, 2), loaded, ...replies.slice(2)] : replies));
    expect(rows()).toEqual(['1 earlier', 'text r2', state === 'loaded' ? 'Context boundary' : 'Context 1 · load', '1 earlier', 'text r4']);
  });
});

describe('expansion', () => {
  it('survives append, prepend, re-indexing and a rail/strip swap', () => {
    const view = start(['p1', 'r3', 'r4']);
    fireEvent.click(count());
    publish(['p1', 'r3', 'r4', 'r5']);
    expect(rows()).toEqual(['text p1', '2 earlier', 'text r3', 'text r4', 'text r5']);
    publish(['p1', 'r1', 'r2', 'r3', 'r4', 'r5']);
    expect(rows()).toHaveLength(7);
    env.width = 700;
    view.rerender(stack({ onReady: vi.fn() }));
    env.width = 1600;
    view.rerender(stack({ onReady: vi.fn() }));
    expect(rows()).toHaveLength(7);
  });

  it('stays only with the part of a split group that holds the stored reply', () => {
    start(['r1', 'r2', 'r3', 'r4']);
    fireEvent.click(count());
    publish(['r1', 'r2', 'p9', 'r3', 'r4']);
    expect(rows()).toEqual(['1 earlier', 'text r1', 'text r2', 'text p9', '1 earlier', 'text r4']);
  });

  it('is never changed by scroll-spy', () => {
    start(['p1', 'r1', 'r2', 'r3']);
    for (const index of [0, 1, 2, 3]) {
      spy(index);
      expect(rows()).toEqual(['text p1', '2 earlier', 'text r3']);
    }
  });

  it('starts collapsed after A to B to A without unmounting the stack', () => {
    const view = start(['p1', 'r1', 'r2']);
    fireEvent.click(count());
    expect(rows()).toContain('text r1');
    view.rerender(stack({ conversationId: 'B' }));
    expect(rows()).not.toContain('text r1');
    view.rerender(stack({ conversationId: 'A' }));
    expect(rows()).toEqual(['text p1', '1 earlier', 'text r2']);
    expect(list.mounts).toBe(1);
  });
});

describe('current row', () => {
  it('is the count row while its chapter is folded, and the chapter once expanded', () => {
    start(['p1', 'r1', 'r2', 'r3']);
    spy(2);
    expect(screen.getByRole('button', { current: 'location' })).toBe(count());
    expect(count()).toHaveClass('active');
    expect(count()).toHaveAttribute('data-active', 'true');
    expect(count().nextElementSibling).toBe(row('r3'));
    fireEvent.click(count());
    expect(screen.getByRole('button', { current: 'location' })).toBe(row('r2'));
    expect(trail().querySelectorAll('[data-active="true"], .active')).toHaveLength(1);
  });

  it('is absent when no chapter is in range', () => {
    start(['p1', 'r1', 'r2']);
    act(() => list.range!({ startIndex: -1, endIndex: -1 }));
    expect(screen.queryByRole('button', { current: 'location' })).toBeNull();
  });
});

describe('a range that arrives before its chapters', () => {
  it.each([
    ['in a loaded conversation', ['p1', 'r1', 'p2'], { startIndex: 1, endIndex: 2 }, 'r1'],
    ['for the first message of an empty conversation', ['p1'], { startIndex: 0, endIndex: 0 }, 'p1'],
  ])('marks the current chapter %s', (_name, ids, range, expected) => {
    render(stack());
    act(() => list.publish!([]));
    act(() => list.range!(range));
    expect(screen.queryByRole('button', { current: 'location' })).toBeNull();
    publish(ids);
    expect(screen.getByRole('button', { current: 'location' })).toBe(row(expected));
  });

  it('does not apply a range of another conversation', () => {
    const view = start(['p1', 'p2']);
    spy(1);
    view.rerender(stack({ conversationId: 'B' }));
    publish([]);
    publish(['p8', 'p9']);
    expect(screen.queryByRole('button', { current: 'location' })).toBeNull();
    spy(0);
    expect(screen.getByRole('button', { current: 'location' })).toBe(row('p8'));
  });
});

describe('reveal', () => {
  beforeEach(() => {
    vi.spyOn(HTMLElement.prototype, 'offsetTop', 'get').mockImplementation(function (this: HTMLElement) { return Array.from(this.parentElement!.children).indexOf(this) * 30; });
    vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(30);
  });
  const many = ['r1', 'r2', ...Array.from({ length: 40 }, (_, index) => `p${index}`)];
  const folded = [...many, 'x1', 'x2', 'x3', 'p98', 'p99'];
  const height = (value: number) => vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(value);

  it.each([300, 60])('keeps the count row and the latest reply fully in view in a %ipx rail', (px) => {
    height(px);
    start(folded);
    for (const from of [0, folded.length - 1]) {
      spy(from);
      spy(folded.indexOf('x2'));
      const top = trail().scrollTop;
      expect(count(1).offsetTop).toBeGreaterThanOrEqual(top);
      expect(row('x3').offsetTop + 30).toBeLessThanOrEqual(top + px);
    }
  });

  it('prefers the latest reply when both rows do not fit', () => {
    height(40);
    start(folded);
    spy(folded.indexOf('x1'));
    const top = trail().scrollTop;
    expect(row('x3').offsetTop).toBeGreaterThanOrEqual(top);
    expect(row('x3').offsetTop + 30).toBeLessThanOrEqual(top + 40);
  });

  it('runs when an append folds a visible reply, and not when expansion changes', () => {
    height(300);
    start(folded);
    spy(folded.indexOf('x3'));
    trail().scrollTop = 0;
    fireEvent.click(count(0));
    expect(trail().scrollTop).toBe(0);
    fireEvent.click(count(0));
    publish([...folded.slice(0, -2), 'x4', 'p98', 'p99']);
    expect(count(1)).toHaveClass('active');
    expect(count(1).offsetTop).toBeGreaterThanOrEqual(trail().scrollTop);
    expect(row('x4').offsetTop + 30).toBeLessThanOrEqual(trail().scrollTop + 300);
  });
});

describe('focus', () => {
  it.each([
    ['1 to 2', ['p1', 'r1'], 'r1', ['p1', 'r1', 'r2']],
    ['2 to 3', ['p1', 'r1', 'r2'], 'r2', ['p1', 'r1', 'r2', 'r3']],
  ])('moves from a reply folded by an append (%s) to its count row', (_name, before, focused, after) => {
    start(before);
    const focus = vi.spyOn(HTMLElement.prototype, 'focus');
    act(() => row(focused).focus());
    focus.mockClear();
    publish(after);
    expect(document.activeElement).toBe(count());
    expect(focus).toHaveBeenCalledWith({ preventScroll: true });
  });

  it('stays on the count row across an append', () => {
    start(['p1', 'r1', 'r2']);
    const button = count();
    act(() => button.focus());
    publish(['p1', 'r1', 'r2', 'r3']);
    expect(count()).toBe(button);
    expect(document.activeElement).toBe(button);
  });

  it('moves to the replacement count row after a prepend', () => {
    start(['p1', 'r3', 'r4']);
    const button = count();
    act(() => button.focus());
    publish(['p1', 'r1', 'r3', 'r4']);
    expect(count()).not.toBe(button);
    expect(document.activeElement).toBe(count());
  });

  it('moves to the count row when its group collapses around a focused earlier reply', () => {
    start(['p1', 'r1', 'r2', 'r3']);
    fireEvent.click(count());
    act(() => row('r1').focus());
    fireEvent.click(count());
    expect(document.activeElement).toBe(count());
  });

  it.each([
    ['the count row holding its last reply', ['r1', 'p9', 'r2', 'r3'], () => count()],
    ['its last reply when no count row holds it', ['r1', 'p8', 'r2', 'p9', 'r3'], () => row('r3')],
  ])('moves from a count row removed by a split to %s', (_name, after, expected) => {
    start(['r1', 'r2', 'r3']);
    act(() => count().focus());
    publish(after);
    expect(document.activeElement).toBe(expected());
  });

  it('is not taken when the reader moved elsewhere, or when the reply left the rail', () => {
    const outside = document.createElement('input');
    document.body.append(outside);
    start(['p1', 'r1']);
    act(() => row('r1').focus());
    act(() => outside.focus());
    publish(['p1', 'r1', 'r2']);
    expect(document.activeElement).toBe(outside);
    act(() => outside.blur());
    publish(['p1', 'r1', 'r2', 'r3']);
    expect(document.activeElement).toBe(document.body);
    act(() => row('r3').focus());
    publish(['p1']);
    expect(document.activeElement).toBe(document.body);
    outside.remove();
  });
});

describe('focus when pressing a button blurs the focused row first (Safari)', () => {
  const press = (target: HTMLElement, focused: HTMLElement) => {
    fireEvent.pointerDown(target);
    act(() => focused.blur());
  };

  it('moves to the count row that collapsed around it', () => {
    start(['p1', 'r1', 'r2', 'r3']);
    fireEvent.click(count());
    act(() => row('r1').focus());
    press(count(), row('r1'));
    fireEvent.pointerUp(count());
    fireEvent.click(count());
    expect(document.activeElement).toBe(count());
  });

  it('is forgotten after a press that unmounts nothing', async () => {
    start(['p1', 'r1', 'r2']);
    act(() => row('r2').focus());
    press(count(), row('r2'));
    fireEvent.pointerUp(count());
    await act(() => new Promise((resolve) => { setTimeout(resolve, 5); }));
    publish(['p1', 'r1', 'r2', 'r3']);
    expect(document.activeElement).toBe(document.body);
  });
});

describe('focus the rail no longer holds', () => {
  it('is forgotten on blur even when nothing else took focus', () => {
    start(['p1', 'r1']);
    act(() => row('r1').focus());
    act(() => row('r1').blur());
    publish(['p1', 'r1', 'r2']);
    expect(document.activeElement).toBe(document.body);
  });

  it('is left alone when another element has it, though the rail saw no blur', () => {
    const outside = document.createElement('input');
    document.body.append(outside);
    const swallow = (event: Event) => event.stopImmediatePropagation();
    start(['p1', 'r1']);
    act(() => row('r1').focus());
    window.addEventListener('focusout', swallow, true);
    try {
      act(() => outside.focus());
      publish(['p1', 'r1', 'r2']);
      expect(document.activeElement).toBe(outside);
    } finally {
      window.removeEventListener('focusout', swallow, true);
      outside.remove();
    }
  });
});

describe('readiness with a folded current chapter', () => {
  const replies = Array.from({ length: 4 }, (_, index) => `x${index}`);
  const ids = [...Array.from({ length: 80 }, (_, index) => `p${index}`), ...replies];
  function harness() {
    const send = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 204 }));
    const controller = new ViewJourneyLifecycle(defaultViewIdentity('ordinary', 'navigation'), new ViewJourneyReporter({ sampleRate: 1, send }), () => 0);
    // Only the last two rail rows fall inside the visible rail.
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      if (this.parentElement?.id !== 'conversation-nav-trail') return new DOMRect(0, 0, 100, 90);
      const siblings = Array.from(this.parentElement.children);
      return new DOMRect(0, (siblings.indexOf(this) - (siblings.length - 2)) * 30, 100, 30);
    });
    const ready = vi.fn(controller.chaptersReady);
    const { container } = start(ids, { onReady: ready });
    controller.attach(container);
    const hydrate = () => {
      controller.snapshotReceived(crypto.randomUUID(), crypto.randomUUID());
      controller.hydrationReady(crypto.randomUUID(), crypto.randomUUID(), ids.length);
      controller.tailAnchorSettled();
    };
    return { controller, send, ready, hydrate };
  }
  const payload = (send: ReturnType<typeof harness>['send']) => JSON.parse(send.mock.calls[0]![1]!.body as string);

  it('accepts the reply row after the count row', async () => {
    vi.useFakeTimers();
    const { controller, send, ready, hydrate } = harness();
    try {
      spy(81);
      expect(count()).toHaveClass('active');
      hydrate();
      controller.inspect();
      await vi.advanceTimersByTimeAsync(0);
      expect(payload(send)).toMatchObject({ outcome: 'ready', observer_scan_limited: false });
      expect(ready).toHaveBeenLastCalledWith(ids.length);
    } finally {
      controller.finish('canceled');
      vi.useRealTimers();
    }
  });

  it('is reached by the observer alone when the count row becoming current is the only later commit', async () => {
    const { controller, send, hydrate } = harness();
    const settle = () => new Promise((resolve) => { setTimeout(resolve, 60); });
    try {
      hydrate();
      await settle();
      expect(send).not.toHaveBeenCalled();
      spy(81);
      await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
      expect(payload(send)).toMatchObject({ outcome: 'ready' });
    } finally {
      controller.finish('canceled');
    }
  });
});
