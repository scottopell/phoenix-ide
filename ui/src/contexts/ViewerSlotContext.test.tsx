// Slot-level transition obligations for the unified viewer slot
// (specs/viewer_slot). Prose persistence/restoration is covered through the
// adapter in FileExplorerContext.test.tsx; this file covers the discriminated
// union: open/close transitions, the structural single-slot mutex, malformed
// URL normalization, and the browser-session edges.

import { describe, it, expect, beforeEach } from 'vitest';
import { render, act, waitFor, fireEvent } from '@testing-library/react';
import { startTransition, Suspense, useEffect, useLayoutEffect, useState } from 'react';
import type { NavigateFunction } from 'react-router-dom';
import { MemoryRouter, Routes, Route, useLocation, useNavigate } from 'react-router-dom';
import { ViewerSlotProvider, useBrowserSessionActive, useReaderNavigationKey, useViewerRestorationSettled, useViewerSlot } from './ViewerSlotContext';
import type { Location } from 'react-router-dom';
import type { ViewerSlotValue } from './ViewerSlotContext';
import { getLastViewer, setLastViewer } from '../storage/lastViewerStorage';

beforeEach(() => { localStorage.clear(); });

function Capture({ onCtx }: { onCtx: (ctx: ViewerSlotValue) => void }) {
  const ctx = useViewerSlot();
  useEffect(() => { onCtx(ctx); }, [ctx, onCtx]);
  return null;
}

function BrowserActiveCapture({ onActive }: { onActive: (active: boolean) => void }) {
  const active = useBrowserSessionActive();
  useEffect(() => { onActive(active); }, [active, onActive]);
  return null;
}

function RestorationCapture({ onSettled }: { onSettled: (settled: boolean) => void }) {
  const settled = useViewerRestorationSettled();
  useEffect(() => { onSettled(settled); }, [settled, onSettled]);
  return null;
}

function LocationCapture({ onSearch }: { onSearch: (s: string) => void }) {
  const location = useLocation();
  useEffect(() => { onSearch(location.search); }, [location.search, onSearch]);
  return null;
}

function ReaderLocationCapture({ onLocation }: { onLocation: (location: Location, readerKey: string) => void }) {
  const location = useLocation();
  const readerKey = useReaderNavigationKey();
  useEffect(() => { onLocation(location, readerKey); }, [location, readerKey, onLocation]);
  return null;
}

function renderSlot(initialEntry: string | Partial<Location> = '/c/conv-A', browserSessionActive = false) {
  let latest: ViewerSlotValue | null = null;
  let search = '';
  let location: Location;
  let readerKey = '';
  render(
    <MemoryRouter initialEntries={[initialEntry]}>
      <Routes>
        <Route
          path="/c/:slug"
          element={
            <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={browserSessionActive}>
              <Capture onCtx={(c) => { latest = c; }} />
              <LocationCapture onSearch={(s) => { search = s; }} />
              <ReaderLocationCapture onLocation={(next, key) => { location = next; readerKey = key; }} />
            </ViewerSlotProvider>
          }
        />
      </Routes>
    </MemoryRouter>,
  );
  return { get: () => latest!, search: () => search, location: () => location, readerKey: () => readerKey };
}

describe('ViewerSlot — reader navigation identity', () => {
  it.each(['reader navigation', 'viewer replacement'] as const)('keeps the committed reader identity when a suspended %s is interrupted by closing the old viewer', async interruption => {
    let latest: ViewerSlotValue;
    let committedLocation: Location;
    let committedReaderKey = '';
    let navigate: NavigateFunction;
    let suspendedAttempts = 0;
    const suspended = new Promise<void>(() => {});
    function InterruptibleContent() {
      const location = useLocation();
      const routeNavigate = useNavigate();
      useEffect(() => { navigate = routeNavigate; }, [routeNavigate]);
      if (location.search.includes('interrupted') || location.search.includes('presentation=pane')) {
        suspendedAttempts += 1;
        throw suspended;
      }
      return <span>committed reader</span>;
    }
    const { queryByText } = render(
      <MemoryRouter initialEntries={[{
        pathname: '/c/conv-A',
        search: '?source_transcript=row-1&viewer=message&message=1&presentation=fullscreen',
        hash: '#message-m-1',
        state: { chapterSelection: 'pending' },
      }]}>
        <Suspense fallback={<span>suspended reader</span>}>
          <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={false}>
            <Capture onCtx={ctx => { latest = ctx; }} />
            <ReaderLocationCapture onLocation={(location, key) => { committedLocation = location; committedReaderKey = key; }} />
            <InterruptibleContent />
          </ViewerSlotProvider>
        </Suspense>
      </MemoryRouter>,
    );
    const oldViewer = latest!;
    const oldLocation = committedLocation!;
    const oldReaderKey = committedReaderKey;
    await act(async () => {
      startTransition(() => {
        if (interruption === 'reader navigation') navigate('?source_transcript=interrupted#message-other');
        else oldViewer.setPresentation('pane');
      });
    });
    expect(suspendedAttempts).toBeGreaterThan(0);
    expect(queryByText('committed reader')).not.toBeNull();
    expect(queryByText('suspended reader')).toBeNull();
    expect(latest!).toBe(oldViewer);
    expect(committedLocation!).toBe(oldLocation);

    act(() => oldViewer.close());

    expect(latest!.slot.kind).toBe('none');
    expect(committedLocation!.key).not.toBe(oldLocation.key);
    expect(committedReaderKey).toBe(oldReaderKey);
    expect(committedLocation!.search).toBe('?source_transcript=row-1');
    expect(committedLocation!.hash).toBe(oldLocation.hash);
    expect(committedLocation!.state).toEqual(oldLocation.state);
  });

  it('does not consume a newer viewer replacement queued by a child layout effect', () => {
    let latest: ViewerSlotValue;
    let readerKey = '';
    function ClosePaneOnCommit() {
      const ctx = useViewerSlot();
      useLayoutEffect(() => {
        if (ctx.slot.kind === 'message' && ctx.slot.presentation === 'pane') ctx.close();
      }, [ctx]);
      return null;
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A?viewer=message&message=1&presentation=fullscreen']}>
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={false}>
          <Capture onCtx={ctx => { latest = ctx; }} />
          <ReaderLocationCapture onLocation={(_location, key) => { readerKey = key; }} />
          <ClosePaneOnCommit />
        </ViewerSlotProvider>
      </MemoryRouter>,
    );
    const initialReaderKey = readerKey;
    act(() => latest!.setPresentation('pane'));
    expect(latest!.slot.kind).toBe('none');
    expect(readerKey).toBe(initialReaderKey);
  });

  it.each([null, 'opaque-router-state', { chapterSelection: 'pending', context: { id: 'retained' } }])('preserves hash, reader query, state (%j), and reader identity on viewer writes', state => {
    const h = renderSlot({ pathname: '/c/conv-A', search: '?source_transcript=row-1&source_tool=send-1&other=retained', hash: '#message-m-1', state });
    const readerKey = h.readerKey();
    let locationKey = h.location().key;
    for (const mutate of [
      () => h.get().openMessage(1, 'fullscreen', 'm-1'),
      () => h.get().setPresentation('pane'),
      () => h.get().openProse('/repo/a.ts', '/repo'),
      () => h.get().setPresentation('fullscreen'),
      () => h.get().close(),
    ]) {
      act(mutate);
      expect(h.readerKey()).toBe(readerKey);
      expect(h.location().key).not.toBe(locationKey);
      expect(h.location().hash).toBe('#message-m-1');
      expect(h.location().state).toEqual(state);
      expect(h.search()).toContain('source_transcript=row-1&source_tool=send-1&other=retained');
      locationKey = h.location().key;
    }
  });

  it('restores only stored viewer params without replacing the destination reader identity', () => {
    setLastViewer('conv-A', 'viewer=message&message=1&presentation=fullscreen&source_transcript=stale&unrelated=stale');
    const state = { chapterSelection: 'pending' };
    const h = renderSlot({ pathname: '/c/conv-A', key: 'in-app-entry', search: '?source_transcript=selected&unrelated=destination', hash: '#message-selected', state });
    expect(h.get().slot.kind).toBe('message');
    expect(h.readerKey()).toBe('in-app-entry');
    expect(h.location().key).not.toBe('in-app-entry');
    expect(h.search()).toContain('source_transcript=selected&unrelated=destination');
    expect(h.search()).not.toContain('stale');
    expect(h.location().hash).toBe('#message-selected');
    expect(h.location().state).toEqual(state);
  });

  it('normalizes malformed viewer params without changing reader identity, hash, or state', () => {
    const state = { chapterSelection: 'pending' };
    const h = renderSlot({ pathname: '/c/conv-A', search: '?viewer=bogus&source_transcript=row-1', hash: '#message-m-1', state });
    expect(h.get().slot.kind).toBe('none');
    expect(h.readerKey()).toBe('default');
    expect(h.search()).toBe('?source_transcript=row-1');
    expect(h.location().hash).toBe('#message-m-1');
    expect(h.location().state).toEqual(state);
  });
});

describe('ViewerSlot — open/close transitions', () => {
  it('opens prose and browser, and closes back to none', () => {
    const h = renderSlot();
    expect(h.get().slot.kind).toBe('none');

    act(() => { h.get().openProse('/repo/a.ts', '/repo'); });
    expect(h.get().slot.kind).toBe('prose');
    expect(h.search()).toContain('viewer=prose');

    act(() => { h.get().openBrowser(); });
    expect(h.get().slot.kind).toBe('browser');
    expect(h.search()).toContain('viewer=browser');

    act(() => { h.get().close(); });
    expect(h.get().slot.kind).toBe('none');
    expect(h.search()).not.toContain('viewer=');
  });
});

describe('ViewerSlot — message kind', () => {
  it.each(['pane', 'fullscreen'] as const)(
    'opens a message directly in %s with canonical URL identity',
    (presentation) => {
      const h = renderSlot('/c/conv-A?viewer=inspect&handle=b-7');

      act(() => { h.get().openMessage(42, presentation, 'msg-42', 'row-1:msg-42'); });

      expect(h.get().slot).toEqual({ kind: 'message', presentation, sequenceId: 42, messageId: 'msg-42', occurrenceToken: 'row-1:msg-42' });
      expect(h.search()).toContain('viewer=message');
      expect(h.search()).toContain(`presentation=${presentation}`);
      expect(h.search()).toContain('message=42');
      expect(h.search()).toContain('message_id=msg-42');
      expect(h.search()).toContain('occurrence=row-1%3Amsg-42');
      expect(h.search()).not.toContain('scope=');
      expect(h.search()).not.toContain('handle=');
    },
  );
});

describe('ViewerSlot — inspect kind (REQ-PINSP-007)', () => {
  it('opens the inspector, encoding the opaque handle in the URL', () => {
    const h = renderSlot();
    expect(h.get().slot.kind).toBe('none');

    act(() => { h.get().openInspect('b-7'); });
    expect(h.get().slot).toEqual({ kind: 'inspect', handleId: 'b-7' });
    expect(h.search()).toContain('viewer=inspect');
    expect(h.search()).not.toContain('scope=');
    expect(h.search()).toContain('handle=b-7');

    act(() => { h.get().close(); });
    expect(h.get().slot.kind).toBe('none');
    expect(h.search()).not.toContain('viewer=');
  });

  it('parses an inspect URL on cold entry (URL-as-source-of-truth)', () => {
    const h = renderSlot('/c/conv-A?viewer=inspect&handle=b-3');
    expect(h.get().slot).toEqual({ kind: 'inspect', handleId: 'b-3' });
  });

  it('normalizes an inspect URL missing handle to none', async () => {
    const noHandle = renderSlot('/c/conv-A?viewer=inspect&scope=scope-1');
    expect(noHandle.get().slot.kind).toBe('none');
    await waitFor(() => { expect(noHandle.search()).not.toContain('viewer='); });

  });

  it('clears inspect params when switching to another viewer kind', () => {
    const h = renderSlot();
    act(() => { h.get().openInspect('b-7'); });
    expect(h.search()).not.toContain('scope=');

    act(() => { h.get().openProse('/repo/a.ts', '/repo'); });
    expect(h.get().slot.kind).toBe('prose');
    expect(h.search()).not.toContain('scope=');
    expect(h.search()).not.toContain('handle=');

    act(() => { h.get().openInspect('b-9'); });
    expect(h.search()).not.toContain('file=');
    expect(h.search()).not.toContain('root=');
    expect(h.get().slot).toEqual({ kind: 'inspect', handleId: 'b-9' });
  });
});

describe('ViewerSlot — structural single-slot mutex', () => {
  it('opening browser while prose is open removes the file/root params', () => {
    const h = renderSlot();
    act(() => { h.get().openProse('/repo/a.ts', '/repo'); });
    expect(h.search()).toContain('file=');

    act(() => { h.get().openBrowser(); });
    expect(h.get().slot).toEqual({ kind: 'browser' });
    expect(h.search()).toContain('viewer=browser');
    expect(h.search()).not.toContain('presentation=');
    expect(h.search()).not.toContain('file=');
    expect(h.search()).not.toContain('root=');
  });

  it('opening prose while browser is open sets the file/root params', () => {
    const h = renderSlot();
    act(() => { h.get().openBrowser(); });
    act(() => { h.get().openProse('/repo/b.ts', '/repo'); });
    expect(h.get().slot.kind).toBe('prose');
    expect(h.search()).toContain('viewer=prose');
    expect(h.search()).toContain('file=%2Frepo%2Fb.ts');
  });

  it('writes only valid positive integer line targets for prose opens', () => {
    const h = renderSlot();

    act(() => { h.get().openProse('/repo/a.ts', '/repo', { kind: 'line', lineNumber: 42 }); });
    const validSlot = h.get().slot;
    expect(validSlot.kind).toBe('prose');
    if (validSlot.kind === 'prose') expect(validSlot.file.focus).toEqual({ kind: 'line', lineNumber: 42 });
    expect(h.search()).toContain('line=42');

    act(() => { h.get().openProse('/repo/a.ts', '/repo', { kind: 'line', lineNumber: 0 }); });
    expect(h.search()).not.toContain('line=');
    const zeroSlot = h.get().slot;
    if (zeroSlot.kind === 'prose') expect(zeroSlot.file.focus).toBeUndefined();

    act(() => { h.get().openProse('/repo/a.ts', '/repo', { kind: 'line', lineNumber: 1.5 }); });
    expect(h.search()).not.toContain('line=');
  });
});

describe('ViewerSlot — malformed URL normalization (REQ-VS-012)', () => {
  it('normalizes viewer=prose without a file to none', () => {
    const h = renderSlot('/c/conv-A?viewer=prose');
    expect(h.get().slot.kind).toBe('none');
    expect(h.search()).not.toContain('viewer=');
  });

  it('normalizes an unknown viewer value to none', () => {
    const h = renderSlot('/c/conv-A?viewer=bogus');
    expect(h.get().slot.kind).toBe('none');
    expect(h.search()).not.toContain('viewer=');
  });

  it.each(['workspace', 'active_pr'])('retires %s diff URLs without losing unrelated query params', async (target) => {
    const h = renderSlot(`/c/conv-A?viewer=diff&presentation=fullscreen&target=${target}&keep=yes`);
    expect(h.get().slot.kind).toBe('none');
    await waitFor(() => expect(h.search()).toBe('?keep=yes'));
    act(() => { h.get().openProse('/repo/a.ts', '/repo'); });
    expect(h.get().slot.kind).toBe('prose');
    expect(h.search()).toContain('keep=yes');
  });

  it('writes canonical pane presentation for prose and clears it for browser', () => {
    const h = renderSlot();
    act(() => { h.get().openProse('/repo/a.ts', '/repo'); });
    expect(h.search()).toContain('viewer=prose');
    expect(h.search()).toContain('presentation=pane');

    act(() => { h.get().openBrowser(); });
    expect(h.search()).toContain('viewer=browser');
    expect(h.search()).not.toContain('presentation=');
  });

  it('parses a focused file range without patch provenance', () => {
    const range = renderSlot('/c/conv-A?viewer=prose&file=%2Frepo%2Fsrc%2Fmain.ts&root=%2Frepo&line=40&endLine=64');
    expect(range.get().slot).toEqual({
      kind: 'prose',
      presentation: 'pane',
      file: { path: '/repo/src/main.ts', rootDir: '/repo', focus: { kind: 'range', startLine: 40, endLine: 64 } },
      patchContext: null,
    });
  });

  it('ignores malformed line params instead of jumping to parsed prefixes', () => {
    const junk = renderSlot('/c/conv-A?viewer=prose&file=%2Frepo%2Fa.ts&root=%2Frepo&line=42junk');
    expect(junk.get().slot.kind).toBe('prose');
    const junkSlot = junk.get().slot;
    if (junkSlot.kind === 'prose') expect(junkSlot.file.focus).toBeUndefined();

    const decimal = renderSlot('/c/conv-A?viewer=prose&file=%2Frepo%2Fa.ts&root=%2Frepo&line=1.5');
    expect(decimal.get().slot.kind).toBe('prose');
    const decimalSlot = decimal.get().slot;
    if (decimalSlot.kind === 'prose') expect(decimalSlot.file.focus).toBeUndefined();
  });
});

describe('ViewerSlot — browser-session edges (REQ-VS-008/009)', () => {
  function renderWithFlag() {
    let latest: ViewerSlotValue | null = null;
    let setActive: ((v: boolean) => void) | null = null;
    function Harness() {
      const [active, setActiveState] = useState(false);
      setActive = setActiveState;
      return (
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={active}>
          <Capture onCtx={(c) => { latest = c; }} />
        </ViewerSlotProvider>
      );
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A']}>
        <Routes>
          <Route path="/c/:slug" element={<Harness />} />
        </Routes>
      </MemoryRouter>,
    );
    return { get: () => latest!, setActive: (v: boolean) => setActive!(v) };
  }

  it('rising edge auto-opens the browser viewer when the slot is empty', () => {
    const h = renderWithFlag();
    expect(h.get().slot.kind).toBe('none');
    act(() => { h.setActive(true); });
    expect(h.get().slot.kind).toBe('browser');
  });

  it('rising edge does not steal an open prose viewer', () => {
    const h = renderWithFlag();
    act(() => { h.get().openProse('/repo/a.ts', '/repo'); });
    act(() => { h.setActive(true); });
    expect(h.get().slot.kind).toBe('prose');
  });

  it('falling edge auto-closes the browser viewer and invalidates its snapshot', () => {
    const h = renderWithFlag();
    act(() => { h.setActive(true); });
    expect(h.get().slot.kind).toBe('browser');
    expect(getLastViewer('conv-A')).toContain('viewer=browser');
    act(() => { h.setActive(false); });
    expect(h.get().slot.kind).toBe('none');
    expect(getLastViewer('conv-A')).toBeNull();
  });

  it('discards an inactive stored browser viewer on in-app entry', () => {
    setLastViewer('conv-A', 'viewer=browser');
    let latest: ViewerSlotValue | null = null;
    function Enter() {
      const navigate = useNavigate();
      return <button onClick={() => navigate('/c/conv-A')}>enter</button>;
    }
    const { getByText } = render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<Enter />} />
          <Route path="/c/:slug" element={(
            <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={false}>
              <Capture onCtx={(ctx) => { latest = ctx; }} />
            </ViewerSlotProvider>
          )} />
        </Routes>
      </MemoryRouter>,
    );

    act(() => { fireEvent.click(getByText('enter')); });

    expect(latest!.slot.kind).toBe('none');
    expect(getLastViewer('conv-A')).toBeNull();
  });

  it('preserves a stored browser viewer while session truth is unknown, then discards it when confirmed inactive', () => {
    setLastViewer('conv-A', 'viewer=browser');
    let latest: ViewerSlotValue | null = null;
    let setActive: ((active: boolean | undefined) => void) | null = null;
    function BrowserDestination() {
      const [active, setActiveState] = useState<boolean | undefined>(undefined);
      setActive = setActiveState;
      return (
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={active}>
          <Capture onCtx={(ctx) => { latest = ctx; }} />
        </ViewerSlotProvider>
      );
    }
    function Enter() {
      const navigate = useNavigate();
      return <button onClick={() => navigate('/c/conv-A')}>enter</button>;
    }
    const { getByText } = render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<Enter />} />
          <Route path="/c/:slug" element={<BrowserDestination />} />
        </Routes>
      </MemoryRouter>,
    );

    act(() => { fireEvent.click(getByText('enter')); });
    expect(latest!.slot.kind).toBe('none');
    expect(getLastViewer('conv-A')).toContain('viewer=browser');

    act(() => { setActive!(false); });
    expect(latest!.slot.kind).toBe('none');
    expect(getLastViewer('conv-A')).toBeNull();
  });

  it('restores a durable viewer instead of auto-opening an already-active browser', () => {
    setLastViewer('conv-A', 'viewer=prose&file=%2Frepo%2FREADME.md&root=%2Frepo');
    let latest: ViewerSlotValue | null = null;
    let setActive: ((active: boolean | undefined) => void) | null = null;
    function Destination() {
      const [active, setActiveState] = useState<boolean | undefined>(undefined);
      setActive = setActiveState;
      return (
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={active}>
          <Capture onCtx={(ctx) => { latest = ctx; }} />
        </ViewerSlotProvider>
      );
    }
    function Enter() {
      const navigate = useNavigate();
      return <button onClick={() => navigate('/c/conv-A')}>enter</button>;
    }
    const { getByText } = render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<Enter />} />
          <Route path="/c/:slug" element={<Destination />} />
        </Routes>
      </MemoryRouter>,
    );

    act(() => { fireEvent.click(getByText('enter')); });
    act(() => { setActive!(true); });

    expect(latest!.slot.kind).toBe('prose');

    act(() => { latest!.close(); });
    act(() => { setActive!(false); });
    act(() => { setActive!(true); });
    expect(latest!.slot.kind).toBe('browser');
  });

  it('restores a stored browser viewer only after loaded session truth is active', () => {
    setLastViewer('conv-A', 'viewer=browser');
    let latest: ViewerSlotValue | null = null;
    let restorationSettled = false;
    let setActive: ((active: boolean | undefined) => void) | null = null;
    function BrowserDestination() {
      const [active, setActiveState] = useState<boolean | undefined>(undefined);
      setActive = setActiveState;
      return (
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={active}>
          <Capture onCtx={(ctx) => { latest = ctx; }} />
          <RestorationCapture onSettled={(settled) => { restorationSettled = settled; }} />
        </ViewerSlotProvider>
      );
    }
    function Enter() {
      const navigate = useNavigate();
      return <button onClick={() => navigate('/c/conv-A')}>enter</button>;
    }
    const { getByText } = render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<Enter />} />
          <Route path="/c/:slug" element={<BrowserDestination />} />
        </Routes>
      </MemoryRouter>,
    );

    act(() => { fireEvent.click(getByText('enter')); });
    expect(latest!.slot.kind).toBe('none');
    expect(getLastViewer('conv-A')).toContain('viewer=browser');
    expect(restorationSettled).toBe(false);

    act(() => { setActive!(true); });
    expect(latest!.slot.kind).toBe('browser');
    expect(restorationSettled).toBe(true);
  });

  it.each([
    ['active_pr', 'inactive'],
    ['workspace', 'inactive'],
    ['active_pr', 'active with readiness'],
    ['workspace', 'active before readiness'],
  ])('discards a stored %s diff without replay during %s hydration', (target, hydration) => {
    const stored = `viewer=diff&presentation=fullscreen&target=${target}&filter=stale`;
    setLastViewer('conv-A', stored);
    let latest: ViewerSlotValue | null = null;
    let restorationSettled = false;
    const locations: Location[] = [];
    function Harness() {
      const location = useLocation();
      const navigate = useNavigate();
      const [loaded, setLoaded] = useState(false);
      const [active, setActive] = useState<boolean | undefined>(hydration === 'inactive' ? false : undefined);
      const scopeKey = location.pathname === '/c/conv-A' ? 'conv-A' : undefined;
      return (
        <ViewerSlotProvider scopeKey={scopeKey} browserSessionActive={scopeKey ? active : undefined} browserSessionStateLoaded={loaded}>
          <button onClick={() => navigate('/c/conv-A?filter=current#message-1', { state: { source: 'reader' } })}>enter</button>
          <button onClick={() => setActive(true)}>active</button>
          <button onClick={() => setActive(false)}>inactive</button>
          <button onClick={() => {
            if (hydration === 'active with readiness') setActive(true);
            setLoaded(true);
          }}>load</button>
          <Capture onCtx={(ctx) => { latest = ctx; }} />
          <RestorationCapture onSettled={(settled) => { restorationSettled = settled; }} />
          <ReaderLocationCapture onLocation={(location) => { locations.push(location); }} />
        </ViewerSlotProvider>
      );
    }
    const { getByText } = render(
      <MemoryRouter initialEntries={['/']}>
        <Harness />
      </MemoryRouter>,
    );

    fireEvent.click(getByText('enter'));
    expect(latest!.slot.kind).toBe('none');
    expect(restorationSettled).toBe(false);
    expect(getLastViewer('conv-A')).toBe(stored);
    const entry = locations.at(-1);
    expect(entry).toMatchObject({ search: '?filter=current', hash: '#message-1', state: { source: 'reader' } });
    locations.length = 0;

    if (hydration === 'active before readiness') {
      fireEvent.click(getByText('active'));
      expect(latest!.slot.kind).toBe('none');
      expect(restorationSettled).toBe(false);
      expect(getLastViewer('conv-A')).toBe(stored);
      expect(locations.at(-1)).toBe(entry);
    }
    fireEvent.click(getByText('load'));
    expect(latest!.slot.kind).toBe('none');
    expect(restorationSettled).toBe(true);
    expect(getLastViewer('conv-A')).toBeNull();
    expect(locations.at(-1)).toBe(entry);
    expect(locations.every((location) => location === entry)).toBe(true);

    fireEvent.click(getByText('inactive'));
    fireEvent.click(getByText('active'));
    expect(latest!.slot.kind).toBe('browser');
    expect(restorationSettled).toBe(true);
  });

  it.each([
    ['cold', 'active_pr', 'already active'],
    ['cold', 'workspace', 'already active'],
    ['in-app', 'active_pr', 'already active'],
    ['in-app', 'workspace', 'already active'],
    ['cold', 'active_pr', 'active with readiness'],
    ['cold', 'workspace', 'active before readiness'],
    ['in-app', 'active_pr', 'active before readiness'],
    ['in-app', 'workspace', 'active with readiness'],
  ])('keeps a %s explicit %s diff entry empty during %s hydration', (entry, target, hydration) => {
    const stored = 'viewer=prose&file=%2Frepo%2FREADME.md&root=%2Frepo&keep=stale';
    setLastViewer('conv-A', stored);
    const explicit = {
      pathname: '/c/conv-A',
      search: `?viewer=diff&presentation=fullscreen&target=${target}&keep=current`,
      hash: '#message-1',
    };
    const state = { source: 'reader' };
    let latest: ViewerSlotValue | null = null;
    let restorationSettled = false;
    const visits: { location: Location; readerKey: string }[] = [];
    function Harness() {
      const location = useLocation();
      const navigate = useNavigate();
      const [loaded, setLoaded] = useState(false);
      const [active, setActive] = useState<boolean | undefined>(hydration === 'already active' ? true : undefined);
      const scopeKey = location.pathname === explicit.pathname ? 'conv-A' : undefined;
      return (
        <ViewerSlotProvider scopeKey={scopeKey} browserSessionActive={scopeKey ? active : undefined} browserSessionStateLoaded={loaded}>
          <button onClick={() => navigate(explicit, { state })}>enter diff</button>
          <button onClick={() => setActive(true)}>active</button>
          <button onClick={() => {
            if (hydration === 'active with readiness') setActive(true);
            setLoaded(true);
          }}>load</button>
          <button onClick={() => navigate('/')}>leave</button>
          <button onClick={() => navigate('/c/conv-A?keep=next')}>enter bare</button>
          <Capture onCtx={(ctx) => { latest = ctx; }} />
          <RestorationCapture onSettled={(settled) => { restorationSettled = settled; }} />
          <ReaderLocationCapture onLocation={(location, readerKey) => { visits.push({ location, readerKey }); }} />
        </ViewerSlotProvider>
      );
    }
    const { getByText } = render(
      <MemoryRouter initialEntries={[entry === 'cold' ? { ...explicit, state } : '/']}>
        <Harness />
      </MemoryRouter>,
    );

    if (entry === 'in-app') fireEvent.click(getByText('enter diff'));
    const requested = visits.find((visit) => visit.location.search === explicit.search)!;
    const normalized = visits.at(-1)!;
    expect(normalized.location).toMatchObject({ ...explicit, search: '?keep=current', state });
    expect(normalized.location.key).not.toBe(requested.location.key);
    expect(normalized.readerKey).toBe(requested.location.key);
    expect(restorationSettled).toBe(false);

    if (hydration === 'active before readiness') {
      fireEvent.click(getByText('active'));
      expect(latest!.slot.kind).toBe('none');
      expect(restorationSettled).toBe(false);
      expect(visits.at(-1)?.location).toBe(normalized.location);
      expect(getLastViewer('conv-A')).toBe(stored);
    }
    fireEvent.click(getByText('load'));
    expect(latest!.slot.kind).toBe('none');
    expect(restorationSettled).toBe(true);
    expect(visits.at(-1)?.location).toBe(normalized.location);
    expect(getLastViewer('conv-A')).toBe(stored);

    fireEvent.click(getByText('leave'));
    fireEvent.click(getByText('enter bare'));
    expect(latest!.slot).toMatchObject({ kind: 'prose', file: { path: '/repo/README.md' } });
    expect(restorationSettled).toBe(true);
    const restored = new URLSearchParams(visits.at(-1)?.location.search);
    expect(restored.get('keep')).toBe('next');
    expect(restored.get('viewer')).toBe('prose');
  });

  it('settles and discards a malformed stored viewer snapshot', async () => {
    setLastViewer('conv-A', 'viewer=unknown-kind');
    let restorationSettled = false;
    function Destination() {
      return (
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={false}>
          <RestorationCapture onSettled={(settled) => { restorationSettled = settled; }} />
        </ViewerSlotProvider>
      );
    }
    function Enter() {
      const navigate = useNavigate();
      return <button onClick={() => navigate('/c/conv-A')}>enter</button>;
    }
    const { getByText } = render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<Enter />} />
          <Route path="/c/:slug" element={<Destination />} />
        </Routes>
      </MemoryRouter>,
    );

    act(() => { fireEvent.click(getByText('enter')); });
    await waitFor(() => expect(restorationSettled).toBe(true));
    expect(getLastViewer('conv-A')).toBeNull();
  });

  it('settles and discards an orphan stored snapshot that resolves to no viewer', async () => {
    setLastViewer('conv-A', 'presentation=pane&file=%2Ftmp%2Fa');
    let restorationSettled = false;
    function Destination() {
      return (
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={false}>
          <RestorationCapture onSettled={(settled) => { restorationSettled = settled; }} />
        </ViewerSlotProvider>
      );
    }
    function Enter() {
      const navigate = useNavigate();
      return <button onClick={() => navigate('/c/conv-A')}>enter</button>;
    }
    const { getByText } = render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<Enter />} />
          <Route path="/c/:slug" element={<Destination />} />
        </Routes>
      </MemoryRouter>,
    );

    act(() => { fireEvent.click(getByText('enter')); });
    await waitFor(() => expect(restorationSettled).toBe(true));
    expect(getLastViewer('conv-A')).toBeNull();
  });

  it('closes a browser fall while readiness is pending, then invalidates storage when confirmed', () => {
    setLastViewer('conv-A', 'viewer=browser');
    let latest: ViewerSlotValue | null = null;
    let setActive: ((active: boolean) => void) | null = null;
    let setLoaded: ((loaded: boolean) => void) | null = null;
    function Harness() {
      const [active, setActiveState] = useState(false);
      const [loaded, setLoadedState] = useState(false);
      setActive = setActiveState;
      setLoaded = setLoadedState;
      return (
        <ViewerSlotProvider
          scopeKey="conv-A"
          browserSessionActive={active}
          browserSessionStateLoaded={loaded}
        >
          <Capture onCtx={(ctx) => { latest = ctx; }} />
        </ViewerSlotProvider>
      );
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A']}>
        <Routes>
          <Route path="/c/:slug" element={<Harness />} />
        </Routes>
      </MemoryRouter>,
    );

    act(() => { setActive!(true); });
    expect(latest!.slot.kind).toBe('browser');
    act(() => { setActive!(false); });
    expect(latest!.slot.kind).toBe('none');
    expect(getLastViewer('conv-A')).toContain('viewer=browser');

    act(() => { latest!.openProse('/repo/README.md', '/repo'); });
    expect(getLastViewer('conv-A')).toContain('viewer=prose');
    act(() => { setLoaded!(true); });
    expect(getLastViewer('conv-A')).toContain('viewer=prose');
  });

  it('preserves a durable snapshot when readiness resolves on the browser fall', () => {
    setLastViewer('conv-A', 'viewer=prose&file=%2Frepo%2FREADME.md&root=%2Frepo');
    let latest: ViewerSlotValue | null = null;
    let setState: ((state: { active: boolean; loaded: boolean }) => void) | null = null;
    function Harness() {
      const [state, setStateValue] = useState({ active: false, loaded: false });
      setState = setStateValue;
      return (
        <ViewerSlotProvider
          scopeKey="conv-A"
          browserSessionActive={state.active}
          browserSessionStateLoaded={state.loaded}
        >
          <Capture onCtx={(ctx) => { latest = ctx; }} />
        </ViewerSlotProvider>
      );
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A']}>
        <Routes><Route path="/c/:slug" element={<Harness />} /></Routes>
      </MemoryRouter>,
    );

    act(() => { setState!({ active: true, loaded: false }); });
    expect(latest!.slot.kind).toBe('browser');
    expect(getLastViewer('conv-A')).toContain('viewer=prose');
    act(() => { setState!({ active: false, loaded: true }); });

    expect(latest!.slot.kind).toBe('none');
    expect(getLastViewer('conv-A')).toContain('viewer=prose');
  });

  it('invalidates an unchanged browser snapshot when a pending fall is confirmed', () => {
    setLastViewer('conv-A', 'viewer=browser');
    let latest: ViewerSlotValue | null = null;
    let setActive: ((active: boolean) => void) | null = null;
    let setLoaded: ((loaded: boolean) => void) | null = null;
    function Harness() {
      const [active, setActiveState] = useState(false);
      const [loaded, setLoadedState] = useState(false);
      setActive = setActiveState;
      setLoaded = setLoadedState;
      return (
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={active} browserSessionStateLoaded={loaded}>
          <Capture onCtx={(ctx) => { latest = ctx; }} />
        </ViewerSlotProvider>
      );
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A']}>
        <Routes><Route path="/c/:slug" element={<Harness />} /></Routes>
      </MemoryRouter>,
    );

    act(() => { setActive!(true); });
    act(() => { setActive!(false); });
    expect(latest!.slot.kind).toBe('none');
    expect(getLastViewer('conv-A')).toContain('viewer=browser');
    act(() => { setLoaded!(true); });
    expect(getLastViewer('conv-A')).toBeNull();
  });

  it('hides cached browser activity from public affordances until readiness confirms it', () => {
    let publicActive = true;
    let setLoaded: ((loaded: boolean) => void) | null = null;
    function Harness() {
      const [loaded, setLoadedState] = useState(false);
      setLoaded = setLoadedState;
      return (
        <ViewerSlotProvider
          scopeKey="conv-A"
          browserSessionActive={true}
          browserSessionStateLoaded={loaded}
        >
          <BrowserActiveCapture onActive={(active) => { publicActive = active; }} />
        </ViewerSlotProvider>
      );
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A']}>
        <Routes><Route path="/c/:slug" element={<Harness />} /></Routes>
      </MemoryRouter>,
    );

    expect(publicActive).toBe(false);
    act(() => { setLoaded!(true); });
    expect(publicActive).toBe(true);
  });

  it('does not auto-open when readiness confirms a browser that was already active on entry', () => {
    let latest: ViewerSlotValue | null = null;
    let restorationSettled = false;
    let setLoaded: ((loaded: boolean) => void) | null = null;
    function Harness() {
      const [loaded, setLoadedState] = useState(false);
      setLoaded = setLoadedState;
      return (
        <ViewerSlotProvider
          scopeKey="conv-A"
          browserSessionActive={true}
          browserSessionStateLoaded={loaded}
        >
          <Capture onCtx={(ctx) => { latest = ctx; }} />
          <RestorationCapture onSettled={(settled) => { restorationSettled = settled; }} />
        </ViewerSlotProvider>
      );
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A']}>
        <Routes>
          <Route path="/c/:slug" element={<Harness />} />
        </Routes>
      </MemoryRouter>,
    );

    expect(latest!.slot.kind).toBe('none');
    expect(restorationSettled).toBe(false);
    act(() => { setLoaded!(true); });
    expect(latest!.slot.kind).toBe('none');
    expect(restorationSettled).toBe(true);
  });

  it('auto-opens when loaded session truth rises from unknown to active in the same conversation', () => {
    let latest: ViewerSlotValue | null = null;
    let setActive: ((active: boolean | undefined) => void) | null = null;
    function Harness() {
      const [active, setActiveState] = useState<boolean | undefined>(undefined);
      setActive = setActiveState;
      return (
        <ViewerSlotProvider scopeKey="conv-A" browserSessionActive={active}>
          <Capture onCtx={(ctx) => { latest = ctx; }} />
        </ViewerSlotProvider>
      );
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A']}>
        <Routes>
          <Route path="/c/:slug" element={<Harness />} />
        </Routes>
      </MemoryRouter>,
    );

    expect(latest!.slot.kind).toBe('none');
    act(() => { setActive!(true); });
    expect(latest!.slot.kind).toBe('browser');
  });

  it('entering a conversation whose session is already active is NOT a rising edge', () => {
    let latest: ViewerSlotValue | null = null;
    let setScope: ((s: string) => void) | null = null;
    let setActive: ((v: boolean) => void) | null = null;
    function Harness() {
      const [scope, setScopeState] = useState('conv-A');
      const [active, setActiveState] = useState(false);
      setScope = setScopeState;
      setActive = setActiveState;
      return (
        <ViewerSlotProvider scopeKey={scope} browserSessionActive={active}>
          <Capture onCtx={(c) => { latest = c; }} />
        </ViewerSlotProvider>
      );
    }
    render(
      <MemoryRouter initialEntries={['/c/conv-A']}>
        <Routes>
          <Route path="/c/:slug" element={<Harness />} />
        </Routes>
      </MemoryRouter>,
    );
    expect(latest!.slot.kind).toBe('none');
    act(() => { setScope!('conv-B'); setActive!(true); });
    expect(latest!.slot.kind).toBe('none');
  });
});
