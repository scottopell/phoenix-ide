import { readFileSync, readdirSync } from 'node:fs';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { flushSync } from 'react-dom';
import { MemoryRouter, useLocation } from 'react-router-dom';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Chapter } from '../conversation/conversationChapters';
import { RAIL_MIN_PANE_WIDTH, WIDE_MIN_PANE_WIDTH } from '../conversation/conversationPaneLayout';
import { ConversationMarginSlotProvider, useConversationMarginSlot } from '../contexts/ConversationMarginSlotContext';
import { ViewJourneyLifecycle, defaultViewIdentity } from '../hooks/conversationViewLifecycle';
import { ViewJourneyReporter } from '../hooks/conversationViewTelemetry';
import { ConversationNavStack } from './ConversationNavStack';

const list = vi.hoisted(() => ({
  publish: null as ((chapters: Chapter[]) => void) | null,
  range: null as ((range: { startIndex: number; endIndex: number }) => void) | null,
  mounts: 0,
}));
const env = vi.hoisted(() => ({ width: null as number | null, viewport: 1600 }));
vi.mock('./MessageList', async () => {
  const { forwardRef, useEffect } = await import('react');
  return { MessageList: forwardRef<HTMLDivElement, {
    onChaptersChange: (chapters: Chapter[]) => void;
    onVisibleRangeChange: (range: { startIndex: number; endIndex: number }) => void;
    marginSlot: React.ReactNode;
  }>(function MockList({ onChaptersChange, onVisibleRangeChange, marginSlot }, ref) {
    list.publish = onChaptersChange;
    list.range = onVisibleRangeChange;
    useEffect(() => { list.mounts += 1; }, []);
    return <div ref={ref} id="messages"><div data-render-unit-key="row"><article>Row</article></div>{marginSlot}</div>;
  }) };
});
vi.mock('../hooks/usePaneWidth', () => ({ usePaneWidth: () => env.width }));
vi.mock('../hooks/useMediaQuery', () => ({
  useIsDesktop: () => env.viewport > 1024,
  useIsWideDesktop: () => env.viewport >= 1280,
}));

const prompt = (index: number, label = `Prompt ${index}`): Chapter => ({
  kind: 'prompt', unitIndex: index, sequenceId: index + 1, label, origin: { kind: 'user_api' },
  target: { kind: 'persisted', messageId: `m-${index}`, transcriptId: 't' },
});

function Slot() {
  const slot = useConversationMarginSlot();
  return <output data-testid="slot">{slot ? `${slot.kind}:${slot.element.closest('#messages') !== null}` : 'none'}</output>;
}
function Location() { return <output data-testid="hash">{useLocation().hash}</output>; }

const stack = (onViewChaptersReady?: (count: number) => void) => (
  <MemoryRouter initialEntries={['/c/t']}>
    <ConversationMarginSlotProvider>
      <ConversationNavStack
        messages={[]} pendingMessages={[]} streamingRequestId={null} convState={{ type: 'idle' }}
        onRetry={vi.fn()} onOpenFile={undefined} onViewChaptersReady={onViewChaptersReady}
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 't', generation: 1, transcriptGeneration: 1 } }}
      />
      <Slot /><Location />
    </ConversationMarginSlotProvider>
  </MemoryRouter>
);
const surface = () => document.querySelector('#conversation-nav')?.classList.contains('conversation-rail') ? 'rail' : 'strip';

beforeEach(() => { env.width = null; env.viewport = 1600; list.mounts = 0; });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe('navigation surface selection', () => {
  it.each([
    ['before measurement', 1600, null, 'strip', 'none'],
    ['compact viewport', 1024, 1024, 'strip', 'none'],
    ['desktop viewport with a narrow pane', 1600, RAIL_MIN_PANE_WIDTH - 1, 'strip', 'none'],
    ['desktop-narrow viewport', 1100, 1100, 'rail', 'gutter:true'],
    ['desktop-wide viewport with a mid-width pane', 1600, WIDE_MIN_PANE_WIDTH - 1, 'rail', 'gutter:true'],
    ['desktop-wide viewport', 1600, 1600, 'rail', 'cards:true'],
  ] as const)('%s', (_name, viewport, width, expected, slot) => {
    env.viewport = viewport;
    env.width = width;
    render(stack());
    act(() => list.publish!([prompt(0)]));
    expect(surface()).toBe(expected);
    expect(document.querySelectorAll('#conversation-nav-trail')).toHaveLength(1);
    expect(screen.getByTestId('slot')).toHaveTextContent(slot);
  });

  it('swaps the surface as the pane resizes without remounting the transcript', () => {
    env.width = 1600;
    const { rerender } = render(stack());
    act(() => list.publish!([prompt(0)]));
    for (const [width, expected, slot] of [[700, 'strip', 'none'], [1000, 'rail', 'gutter:true'], [1600, 'rail', 'cards:true']] as const) {
      env.width = width;
      rerender(stack(vi.fn()));
      expect(surface()).toBe(expected);
      expect(document.querySelectorAll('#conversation-nav-trail')).toHaveLength(1);
      expect(screen.getByTestId('slot')).toHaveTextContent(slot);
    }
    expect(list.mounts).toBe(1);
  });
});

describe('page insets', () => {
  it('publishes rail and margin widths on the page and withdraws them for the strip', () => {
    env.width = 1600;
    const page = () => <div data-conversation-layout-root="" data-testid="page">{stack(vi.fn())}</div>;
    const { rerender } = render(page());
    const style = screen.getByTestId('page').style;
    const insets = () => [style.getPropertyValue('--conversation-inset-start'), style.getPropertyValue('--conversation-inset-end')];
    expect(insets()).toEqual(['180px', '240px']);
    env.width = 1000;
    rerender(page());
    expect(insets()).toEqual(['150px', '36px']);
    env.width = 700;
    rerender(page());
    expect(insets()).toEqual(['', '']);
  });

  it('leaves the composer spanning the pane, under the rail and margin', () => {
    const root = `${process.cwd()}/src`;
    const css = readdirSync(root, { recursive: true, encoding: 'utf8' })
      .filter((file) => file.endsWith('.css'))
      .map((file) => readFileSync(`${root}/${file}`, 'utf8'))
      .join('\n');
    const insetRules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
      .filter(([, selector, body]) => /#input-area\b/.test(selector ?? '') && /--conversation-inset-/.test(body ?? ''))
      .map(([, selector]) => selector?.trim());
    expect(insetRules).toEqual([]);
  });
});

describe('usePaneWidth', () => {
  it('measures synchronously before passive effects and ignores hidden zero-width measurements', async () => {
    const { usePaneWidth } = await vi.importActual<typeof import('../hooks/usePaneWidth')>('../hooks/usePaneWidth');
    let resize: ((entries: { contentRect: { width: number } }[]) => void) | undefined;
    vi.stubGlobal('ResizeObserver', class { constructor(callback: typeof resize) { resize = callback; } observe() {} disconnect() {} });
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 900, 10));
    function Probe() {
      const [element, setElement] = useState<HTMLElement | null>(null);
      return <div ref={setElement} data-testid="probe">{String(usePaneWidth(element))}</div>;
    }
    try {
      // Outside act, flushSync returns right after the synchronous commit, so a
      // measurement made in a passive effect would not be visible here yet.
      const host = document.createElement('div');
      document.body.append(host);
      const root = createRoot(host);
      const globals = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
      globals.IS_REACT_ACT_ENVIRONMENT = false;
      try {
        flushSync(() => root.render(<Probe />));
        expect(host).toHaveTextContent('900');
      } finally {
        globals.IS_REACT_ACT_ENVIRONMENT = true;
        act(() => root.unmount());
        host.remove();
      }
      render(<Probe />);
      act(() => resize!([{ contentRect: { width: 0 } }]));
      expect(screen.getByTestId('probe')).toHaveTextContent('900');
      act(() => resize!([{ contentRect: { width: 1200 } }]));
      expect(screen.getByTestId('probe')).toHaveTextContent('1200');
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe('rail items', () => {
  it('shows more of a prompt than the strip and keeps the same accessible stops', () => {
    const long = 'Investigate why the staging deploy hangs after the migration step completes';
    env.width = 1600;
    const { rerender } = render(stack());
    act(() => list.publish!([prompt(0, long)]));
    expect(screen.getByRole('button', { name: `User · API: ${long}` })).toHaveTextContent(long);
    env.width = 700;
    rerender(stack(vi.fn()));
    expect(screen.getByRole('button', { name: /^User · API: Investigate why/ })).toHaveTextContent(/…$/);
  });

  it.each(['Enter', ' '])('jumps on %s', (key) => {
    env.width = 1600;
    render(stack());
    act(() => list.publish!([prompt(0), prompt(1)]));
    const item = screen.getByRole('button', { name: 'User · API: Prompt 1' });
    expect(item).toHaveAttribute('tabindex', '0');
    fireEvent.keyDown(item, { key });
    expect(screen.getByTestId('hash')).toHaveTextContent('#message-m-1');
  });

  it('scrolls the current chapter into view and marks it current', () => {
    env.width = 1600;
    vi.spyOn(HTMLElement.prototype, 'offsetTop', 'get').mockImplementation(function (this: HTMLElement) { return Array.from(this.parentElement!.children).indexOf(this) * 30; });
    vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(30);
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(300);
    render(stack());
    act(() => list.publish!(Array.from({ length: 80 }, (_, index) => prompt(index))));
    act(() => list.range!({ startIndex: 79, endIndex: 79 }));
    expect(screen.getByRole('button', { current: 'location' })).toHaveTextContent('Prompt 79');
    const trail = document.querySelector('#conversation-nav-trail')!;
    expect(trail.scrollTop).toBeGreaterThanOrEqual(80 * 30 - 300);
    act(() => list.range!({ startIndex: 0, endIndex: 0 }));
    expect(trail.scrollTop).toBe(0);
  });
});

describe('rail readiness', () => {
  it.each([3, 80])('reaches ready with %i chapters scrolled to the last one', async (count) => {
    vi.useFakeTimers();
    const send = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 204 }));
    const controller = new ViewJourneyLifecycle(defaultViewIdentity('ordinary', 'navigation'), new ViewJourneyReporter({ sampleRate: 1, send }), () => 0);
    try {
      env.width = 1600;
      // Only the last three rail items fall inside the visible rail.
      vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
        const inRail = this.classList.contains('conversation-nav-item');
        const top = inRail ? (Array.from(this.parentElement!.children).indexOf(this) - (count - 3)) * 30 : 0;
        return new DOMRect(0, top, 100, inRail ? 30 : 90);
      });
      const { container } = render(stack(controller.chaptersReady));
      controller.attach(container);
      act(() => list.publish!(Array.from({ length: count }, (_, index) => prompt(index))));
      act(() => list.range!({ startIndex: count - 1, endIndex: count - 1 }));
      expect(surface()).toBe('rail');
      controller.snapshotReceived(crypto.randomUUID(), crypto.randomUUID());
      controller.hydrationReady(crypto.randomUUID(), crypto.randomUUID(), count);
      controller.tailAnchorSettled();
      controller.inspect();
      await vi.advanceTimersByTimeAsync(0);
      expect(send).toHaveBeenCalledTimes(1);
      expect(JSON.parse(send.mock.calls[0]![1]!.body as string)).toMatchObject({ outcome: 'ready', observer_scan_limited: false });
    } finally {
      controller.finish('canceled');
      vi.useRealTimers();
    }
  });
});
