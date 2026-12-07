import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { api } from '../../api';
import { InlineReactionStore } from '../../conversation/InlineReactionStore';
import { ProductConversationFixture } from './renderFixture';
import { getProductConversationScenario, makeMobileContinuationScenario } from './scenarios';
import { makeCompactEventsScenario } from './eventCards';
import { installProductConversationFixtureApi } from './mockApi';

vi.mock('../../cache', () => ({
  cacheDB: {
    init: vi.fn(() => Promise.resolve()),
    getPendingOps: vi.fn(() => Promise.resolve([])),
    getAllConversations: vi.fn(() => Promise.resolve([])),
    getConversation: vi.fn(() => Promise.resolve(null)),
    getConversationBySlug: vi.fn(() => Promise.resolve(null)),
    putConversation: vi.fn(() => Promise.resolve()),
    syncConversations: vi.fn(() => Promise.resolve()),
  },
}));

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const productConversationCss = readFileSync(`${process.cwd()}/src/pages/ProductConversationPage.css`, 'utf8');

function installReactionGeometry() {
    vi.spyOn(window, 'matchMedia').mockImplementation((query) => ({
      matches: query === '(any-pointer: coarse)', media: query, onchange: null,
      addListener: vi.fn(), removeListener: vi.fn(), addEventListener: vi.fn(), removeEventListener: vi.fn(), dispatchEvent: vi.fn(),
    }));
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (this: HTMLElement) {
      return this.id === 'messages' ? 800 : 0;
    });
    const originalRect = HTMLElement.prototype.getBoundingClientRect;
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      if (this.classList.contains('virtual-transcript__row')) return new DOMRect(0, 0, 390, 120);
      if (this.id === 'messages') return new DOMRect(0, 0, 390, 800);
      return originalRect.call(this);
    });
    Object.defineProperty(Range.prototype, 'getBoundingClientRect', {
      configurable: true,
      value: () => ({ left: 20, top: 100, bottom: 130, right: 250, width: 230, height: 30 }),
    });
}

describe('ProductConversationFixture', () => {
  it('serves the current conversation reminder list without masking unknown API requests', async () => {
    const restore = installProductConversationFixtureApi(getProductConversationScenario('inline-message-reactions'));
    try {
      await expect(api.listReminders('reaction-work')).resolves.toEqual({ reminders: [], awaiting_admission: 0 });
      await expect(fetch('/api/unexpected-fixture-request')).rejects.toThrow('Unexpected fixture API request');
    } finally {
      restore();
    }
  });

  it.each(['ordinary', 'coordinator'] as const)('follows a published %s continuation through the real stream and resumes after disconnect', async (kind) => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(1000);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, top: 0, left: 0, right: 390, bottom: 844, width: 390, height: 844, toJSON: () => ({}) });
    render(<ProductConversationFixture scenario={makeMobileContinuationScenario(kind)} />);
    const composer = await screen.findByPlaceholderText('Type a message...');
    await waitFor(() => expect(composer).toBeEnabled());
    const route = document.documentElement.dataset['sourceFixtureLocation'];
    fireEvent.change(composer, { target: { value: 'Unsent mobile draft' } });
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-continue')));
    await waitFor(() => {
      const streamUrl = document.documentElement.dataset['productConversationFixtureEventSourceLastUrl'];
      expect(streamUrl).toBeDefined();
      const parsed = new URL(streamUrl!, window.location.href);
      expect(parsed.pathname).toBe('/api/conversation-reads/stream');
      expect(parsed.searchParams.get('reference')).toBe('fixture-successor');
    });
    await waitFor(() => expect(document.documentElement.dataset['productConversationFixtureActiveTranscriptSubscriptions']).toBe('1'));
    expect(document.documentElement.dataset['sourceFixtureLocation']).toBe(route);
    expect(screen.queryByRole('button', { name: 'Open continuation' })).toBeNull();
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-successor-message')));
    await screen.findByText('Successor is streaming after the handoff.');
    expect(screen.getByPlaceholderText('Type a message...')).toHaveValue('Unsent mobile draft');
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-stream-failure')));
    const failedInstance = Number(document.documentElement.dataset['productConversationFixtureFailedTranscriptInstance']);
    await waitFor(() => {
      expect(Number(document.documentElement.dataset['productConversationFixtureLastDeliveredInitInstance'])).toBeGreaterThan(failedInstance);
      expect(document.documentElement.dataset['productConversationFixtureLastDeliveredInitMember']).toBe('fixture-successor');
    }, { timeout: 10_000 });
    expect(document.documentElement.dataset['productConversationFixtureActiveTranscriptSubscriptions']).toBe('1');
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-successor-message')));
    await screen.findByText('Successor is streaming after reconnect.');
    expect(screen.getAllByText('Successor is streaming after the handoff.')).toHaveLength(1);
    expect(document.documentElement.dataset['sourceFixtureLocation']).toBe(route);
  });

  it.each(['ordinary', 'coordinator'] as const)('keeps the %s composer through compaction, cold hydration, pending opening and upload completion', async kind => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(1000);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, top: 0, left: 0, right: 390, bottom: 844, width: 390, height: 844, toJSON: () => ({}) });
    render(<ProductConversationFixture scenario={makeMobileContinuationScenario(kind)} />);
    const textarea = await screen.findByPlaceholderText<HTMLTextAreaElement>('Type a message...');
    await waitFor(() => expect(textarea).toBeEnabled());
    fireEvent.change(textarea, { target: { value: 'Keep this embedded draft' } });
    textarea.focus();
    textarea.setSelectionRange(5, 9);
    act(() => {
      window.dispatchEvent(new Event('product-conversation-fixture-hold-opening'));
      window.dispatchEvent(new Event('product-conversation-fixture-hold-successor'));
      window.dispatchEvent(new Event('product-conversation-fixture-hold-successor-readback'));
      window.dispatchEvent(new Event('product-conversation-fixture-hold-upload'));
      fireEvent.drop(document.getElementById('input-area')!, {
        dataTransfer: { types: ['Files'], files: [new File(['text'], 'notes.txt', { type: 'text/plain' })] },
      });
    });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Send message' })).toBeDisabled());
    act(() => window.dispatchEvent(new CustomEvent('product-conversation-fixture-phase', { detail: { type: 'awaiting_continuation', attempt: 1 } })));
    await screen.findByText('Compacting conversation...');
    expect(document.getElementById('message-input')).toBe(textarea);
    expect(textarea).toHaveValue('Keep this embedded draft');
    expect(textarea).toHaveFocus();
    expect(screen.queryByRole('button', { name: 'Send message' })).toBeNull();
    act(() => window.dispatchEvent(new CustomEvent('product-conversation-fixture-phase', { detail: { type: 'context_exhausted', summary: 'manual continuation' } })));
    await waitFor(() => expect(screen.queryByText('Compacting conversation...')).toBeNull());
    expect(document.getElementById('message-input')).toBe(textarea);
    expect(textarea).toHaveValue('Keep this embedded draft');
    expect(textarea).toHaveFocus();
    expect(screen.queryByRole('button', { name: 'Send message' })).toBeNull();
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-continue')));
    await waitFor(() => expect(new URL(document.documentElement.dataset['productConversationFixtureEventSourceLastUrl']!, window.location.href).searchParams.get('reference')).toBe('fixture-successor'));
    expect(document.getElementById('message-input')).toBe(textarea);
    expect(textarea).toHaveValue('Keep this embedded draft');
    expect(textarea).toHaveFocus();
    expect(screen.queryByRole('button', { name: 'Send message' })).toBeNull();

    act(() => window.dispatchEvent(new Event('product-conversation-fixture-release-successor-readback')));
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-release-successor')));
    await waitFor(() => expect(document.documentElement.dataset['productConversationFixtureLastDeliveredInitMember']).toBe('fixture-successor'));
    expect(document.documentElement.dataset['productConversationFixtureActiveTranscriptSubscriptions']).toBe('1');
    expect(document.getElementById('message-input')).toBe(textarea);
    expect(textarea).toHaveValue('Keep this embedded draft');
    expect(textarea).toHaveFocus();
    expect([textarea.selectionStart, textarea.selectionEnd]).toEqual([5, 9]);
    expect(screen.queryByRole('button', { name: 'Send message' })).toBeNull();
    fireEvent.submit(textarea.closest('form')!);
    expect(document.documentElement.dataset['productConversationFixtureSendCount'] ?? '0').toBe('0');
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-complete-upload')));
    await screen.findByText('notes.txt');
    expect(screen.queryByRole('button', { name: 'Send message' })).toBeNull();
    fireEvent.submit(textarea.closest('form')!);
    expect(document.documentElement.dataset['productConversationFixtureSendCount'] ?? '0').toBe('0');
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-fail-opening-retry')));
    fireEvent.click(screen.getByRole('button', { name: 'Retry saved handoff' }));
    await screen.findByText('Fixture opening dispatch failed');
    expect(screen.getByRole('status', { name: 'Continuation opening pending' })).toBeInTheDocument();
    expect(document.documentElement.dataset['productConversationFixtureOpeningRetryPredecessor']).toBe(makeMobileContinuationScenario(kind).snapshot?.latest_transcript_row_id);
    expect(document.documentElement.dataset['productConversationFixtureOpeningRetryCount']).toBe('1');
    expect(document.getElementById('message-input')).toBe(textarea);
    expect(textarea).toHaveValue('Keep this embedded draft');
    fireEvent.submit(textarea.closest('form')!);
    expect(document.documentElement.dataset['productConversationFixtureSendCount'] ?? '0').toBe('0');
    fireEvent.click(screen.getByRole('button', { name: 'Retry saved handoff' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Send message' })).toBeEnabled());
    expect(document.documentElement.dataset['productConversationFixtureOpeningRetryCount']).toBe('2');
    expect(screen.queryByRole('status', { name: 'Continuation opening pending' })).toBeNull();
    expect(document.getElementById('message-input')).toBe(textarea);
    expect(textarea).toHaveValue('Keep this embedded draft');
  });

  it.each(['ordinary', 'coordinator'] as const)('retains the %s composer after failed continuation readback and retries without reload', async kind => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(1000);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, top: 0, left: 0, right: 390, bottom: 844, width: 390, height: 844, toJSON: () => ({}) });
    render(<ProductConversationFixture scenario={makeMobileContinuationScenario(kind)} />);
    const composer = await screen.findByPlaceholderText('Type a message...');
    await waitFor(() => expect(composer).toBeEnabled());
    fireEvent.change(composer, { target: { value: 'Retained after readback failure' } });
    composer.focus();
    act(() => {
      window.dispatchEvent(new Event('product-conversation-fixture-fail-snapshot'));
      window.dispatchEvent(new Event('product-conversation-fixture-continue'));
    });
    expect(await screen.findByRole('alert', { name: 'Live view refresh failed' })).toHaveTextContent('Fixture continuation snapshot unavailable');
    expect(document.getElementById('message-input')).toBe(composer);
    expect(composer).toHaveValue('Retained after readback failure');
    expect(composer).toHaveFocus();
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-restore-snapshot')));
    fireEvent.click(screen.getByRole('button', { name: 'Retry live view' }));
    await waitFor(() => {
      const url = document.documentElement.dataset['productConversationFixtureEventSourceLastUrl'];
      expect(new URL(url!, window.location.href).searchParams.get('reference')).toBe('fixture-successor');
    });
    expect(screen.getByPlaceholderText('Type a message...')).toHaveValue('Retained after readback failure');
    expect(screen.queryByRole('alert', { name: 'Live view refresh failed' })).toBeNull();
  });

  it.each(['ordinary-lazy-history', 'global-lazy-history'] as const)('keeps an explicit loaded prompt selection when the %s unloaded-boundary read resolves', async (id) => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(1000);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, top: 0, left: 0, right: 960, bottom: 1000, width: 960, height: 1000, toJSON: () => ({}) });
    const { container } = render(<ProductConversationFixture scenario={getProductConversationScenario(id)} />);
    await waitFor(() => expect(container.querySelector(`[data-product-conversation-fixture-ready="${id}"]`)).not.toBeNull());
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-hold-older')));
    fireEvent.click(screen.getByRole('button', { name: 'Load context boundary 2' }));
    await waitFor(() => expect(document.documentElement.dataset['productConversationFixtureOlderSnapshotRequests']).toBe('1'));
    fireEvent.click(await screen.findByRole('button', { name: /Member 3 request$/ }));
    await waitFor(() => expect(document.documentElement.dataset['sourceFixtureLocation']).toContain('#message-history-prompt-3'));
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-release-older')));
    await screen.findByRole('button', { name: 'Context boundary 2' });
    expect(document.documentElement.dataset['sourceFixtureLocation']).toContain('#message-history-prompt-3');
    expect(document.documentElement.dataset['productConversationFixtureOlderSnapshotRequests']).toBe('1');
    expect(screen.getByPlaceholderText('Type a message...')).toBeEnabled();
  });

  it.each(['ordinary', 'coordinator'] as const)('keeps the %s successor pending when readback succeeds with a stale predecessor snapshot', async kind => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(1000);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, top: 0, left: 0, right: 390, bottom: 844, width: 390, height: 844, toJSON: () => ({}) });
    render(<ProductConversationFixture scenario={makeMobileContinuationScenario(kind)} />);
    const composer = await screen.findByPlaceholderText('Type a message...');
    await waitFor(() => {
      expect(composer).toBeEnabled();
      expect(Number(document.documentElement.dataset['productConversationFixtureActiveTranscriptSubscriptions'])).toBeGreaterThan(0);
    });
    const route = document.documentElement.dataset['sourceFixtureLocation'];
    fireEvent.change(composer, { target: { value: 'Retain across successful stale readback' } });
    composer.focus();
    const requests = Number(document.documentElement.dataset['productConversationFixtureSnapshotRequests'] ?? '0');
    act(() => {
      window.dispatchEvent(new Event('product-conversation-fixture-stale-snapshot'));
      window.dispatchEvent(new Event('product-conversation-fixture-continue'));
    });
    await waitFor(() => expect(Number(document.documentElement.dataset['productConversationFixtureSnapshotRequests'])).toBeGreaterThan(requests));
    expect(await screen.findByRole('status', { name: 'Continuation readback pending' })).toBeInTheDocument();
    expect(screen.queryByRole('alert', { name: 'Live view refresh failed' })).toBeNull();
    expect(document.getElementById('message-input')).toBe(composer);
    expect(composer).toHaveValue('Retain across successful stale readback');
    expect(composer).toHaveFocus();
    expect(document.documentElement.dataset['productConversationFixtureLastDeliveredInitMember']).not.toBe('fixture-successor');
    act(() => window.dispatchEvent(new Event('product-conversation-fixture-restore-snapshot')));
    fireEvent.click(screen.getByRole('button', { name: 'Retry live view' }));
    await waitFor(() => expect(document.documentElement.dataset['productConversationFixtureLastDeliveredInitMember']).toBe('fixture-successor'));
    expect(screen.queryByRole('status', { name: 'Continuation readback pending' })).toBeNull();
    expect(document.getElementById('message-input')).toBe(composer);
    expect(composer).toHaveValue('Retain across successful stale readback');
    expect(document.documentElement.dataset['sourceFixtureLocation']).toBe(route);
  });

  it.each(['source-call-ordinary', 'source-call-global'] as const)('resolves the real %s alias and expands its exact source call', async (id) => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(1000);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({ x: 0, y: 0, top: 0, left: 0, right: 960, bottom: 1000, width: 960, height: 1000, toJSON: () => ({}) });
    render(<ProductConversationFixture scenario={getProductConversationScenario(id)} />);
    const sourceLinks = await screen.findAllByRole('link', { name: /transcript ID source-member · source call$/ });
    const sourceLink = sourceLinks.find(link => link.closest('#message-received-send'));
    expect(sourceLink).toBeDefined();
    const exactTranscript = vi.spyOn(api, 'getConversation');
    fireEvent.click(sourceLink!);
    const sourceRoute = id === 'source-call-global' ? '/global' : '/c/source-member';
    await waitFor(() => expect(document.documentElement.dataset['sourceFixtureLocation']).toBe(
      `${sourceRoute}?source_transcript=source-member&source_tool=source-send-call#message-source-assistant`,
    ));
    await waitFor(() => expect(document.querySelector('#message-source-assistant [data-tool-id="source-send-call"]')?.textContent).toContain('Source jump fixture payload'));
    if (id === 'source-call-global') expect(exactTranscript).toHaveBeenCalledWith('source-member');
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('resolves current Global and its exact source member to the same fixture aggregate', async () => {
    const scenario = getProductConversationScenario('source-call-global');
    const restore = installProductConversationFixtureApi({
      ...scenario,
      sourceSnapshot: { ...scenario.sourceSnapshot!, product_conversation_id: 'fixture-source-global' },
    });
    try {
      const { conversation } = await api.ensureGlobalCoordinator();
      expect(conversation.id).toBe('current-global');
      expect(await api.resolveCoordinatorRoute(conversation.id)).toEqual({ coordinator_id: 'fixture-source-global' });
      expect(await api.resolveCoordinatorRoute('source-member')).toEqual({ coordinator_id: 'fixture-source-global' });
    } finally {
      restore();
    }
  });

  it('keeps the fixture default metadata projection distinct from web history without live API fallback', async () => {
    const scenario = getProductConversationScenario('ordinary-lazy-history');
    const { container } = render(<ProductConversationFixture scenario={scenario} />);
    await waitFor(() => expect(container.querySelector('[data-product-conversation-fixture-ready="ordinary-lazy-history"]')).not.toBeNull());
    const snapshot = await api.getProductConversationSnapshot('fixture-product-conversation', { message_limit: 1 });
    expect(snapshot).not.toHaveProperty('boundaries');
    expect(snapshot.segments[0]?.handoff?.summary).toBe('Preserved summary from member 1');
    expect(snapshot.segments[1]?.handoff?.summary).toBe('Preserved summary from member 2');
    expect(snapshot.segments.flatMap(segment => segment.messages).some(message => message.message_type === 'continuation')).toBe(false);
  });

  it.each(['ordinary-lazy-history', 'global-lazy-history'] as const)('loads both older cursor pages through the real %s adapter and keeps newest composer ownership', async (id) => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(1000);
    const scenario = getProductConversationScenario(id);
    const { container } = render(<ProductConversationFixture scenario={scenario} />);
    await waitFor(() => expect(container.querySelector(`[data-product-conversation-fixture-ready="${id}"]`)).not.toBeNull());
    const history = vi.spyOn(api, id === 'global-lazy-history' ? 'getCoordinatorHistory' : 'getProductConversationHistorySnapshot');
    const legacy = vi.spyOn(api, 'getProductConversationSnapshot');
    expect(document.documentElement.dataset['productConversationFixtureOlderSnapshotRequests']).toBeUndefined();
    fireEvent.click(screen.getByRole('button', { name: 'Load context boundary 1' }));
    await waitFor(() => expect(document.documentElement.dataset['productConversationFixtureOlderSnapshotRequests']).toBe('2'));
    expect(history.mock.calls.map(call => call[1]?.before)).toEqual(['history-before-3', 'history-before-2']);
    expect(legacy).not.toHaveBeenCalled();
    expect(await screen.findByRole('button', { name: 'Context boundary 1' })).toBeInTheDocument();
    expect(document.documentElement.dataset['sourceFixtureLocation']).toContain('#message-continue-history-1');
    expect(document.documentElement.dataset['productConversationFixtureEventSourceLastUrl']).toContain('history-3');
    expect(screen.getByPlaceholderText('Type a message...')).toBeEnabled();
    if (id === 'global-lazy-history') {
      expect(scenario.snapshot).not.toHaveProperty('ordinary_lifecycle');
      expect(scenario.snapshot).not.toHaveProperty('close');
    }
  });

  it('keeps the Global event receiver distinct from the ordinary source and serves only exercised status reads', async () => {
    const scenario = makeCompactEventsScenario(true);
    const originalFetch = globalThis.fetch;
    const restore = installProductConversationFixtureApi(scenario);
    try {
      expect(scenario.initialEntry).toBe('/global/event-latest');
      expect(scenario.alignedLatestMessages?.map(message => message.message_id)).toEqual(['event-failed', 'event-missing', 'event-human-prompt']);
      expect(await api.resolveCoordinatorRoute('event-latest')).toEqual({ coordinator_id: 'event-latest' });
      expect(await api.resolveCoordinatorRoute('source-member')).toEqual({ coordinator_id: null });
      const receiver = await api.getCoordinatorHistory('event-latest');
      expect(receiver.product_conversation_id).toBe('event-latest');
      expect(receiver).not.toHaveProperty('ordinary_lifecycle');
      await expect(api.getCoordinatorHistory('unknown-global')).rejects.toThrow('Unknown Global member');
      const source = await api.getProductConversationSnapshot('source-member');
      expect(source.product_conversation_id).toBe('source-member');
      expect(source.segments[0]!.messages[0]!.content).toEqual({ text: 'Source conversation for compact event acceptance.' });
      expect(await api.listActiveCoordinatorWatches()).toEqual([]);
      expect(await api.listLiveCoordinatorBashHandles()).toEqual([]);
      expect(document.documentElement.dataset['productConversationFixtureWatchRequests']).toBe('1');
      expect(document.documentElement.dataset['productConversationFixtureLiveBashRequests']).toBe('1');
      await expect(fetch('/api/coordinator/bash/live', { method: 'POST' })).rejects.toThrow('Unexpected fixture API request');
      await expect(fetch('/api/unexpected')).rejects.toThrow('Unexpected fixture API request');
    } finally {
      restore();
    }
    expect(globalThis.fetch).toBe(originalFetch);
  });

  it('keeps quoted Unicode evidence private while redacted event diagnostics stay unchanged', () => {
    const privateScenario = makeCompactEventsScenario(false);
    const redactedScenario = makeCompactEventsScenario(false, true);
    const privateEvents = privateScenario.snapshot!.segments.flatMap(segment => segment.messages).filter(message => message.origin.kind === 'subscription_event');
    const redactedEvents = redactedScenario.snapshot!.segments.flatMap(segment => segment.messages).filter(message => message.origin.kind === 'subscription_event');
    expect(privateEvents[0]!.event_presentation).toMatchObject({ status: 'available', ending_evidence: expect.stringContaining('東京の会話 🦊') });
    for (const [index, message] of redactedEvents.entries()) {
      expect(message.event_presentation).toEqual({ status: 'unavailable', event_id: privateEvents[index]!.event_presentation!.event_id, reason: 'redacted' });
      expect(message.content).toEqual(privateEvents[index]!.content);
      expect(JSON.stringify(message)).not.toContain('Keep deployment paused');
      expect(JSON.stringify(message)).not.toContain('東京の会話 🦊');
    }
  });

  it('preserves origin-aware navigation after mounting a continued transcript again', async () => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(1000);
    const originalRect = HTMLElement.prototype.getBoundingClientRect;
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      if (this.id === 'messages' || this.classList.contains('render-unit')) return { x: 0, y: 0, top: 0, left: 0, right: 900, bottom: 1000, width: 900, height: 1000, toJSON: () => ({}) };
      return originalRect.call(this);
    });
    for (let mount = 0; mount < 2; mount += 1) {
      const fixture = render(<ProductConversationFixture scenario={getProductConversationScenario('input-provenance-continuation')} />);
      await waitFor(() => expect(fixture.container.querySelector('[data-product-conversation-fixture-ready="input-provenance-continuation"]')).not.toBeNull());
      expect(screen.getByRole('button', { name: 'User · API: API request in original transcript' })).toHaveClass('user');
      expect(screen.getByRole('button', { name: /From conversation ID source-product.*Forwarded into continued transcript/ })).toHaveClass('meta');
      expect(await screen.findByRole('button', { name: /From conversation ID source-product.*Queued from source conversation/ })).toHaveClass('meta');
      expect(screen.queryByTitle('Your message')).not.toBeInTheDocument();
      fixture.unmount();
    }
  });

  it('appends two touch-docked source-bound reactions to the actual latest composer without submitting and opens the older reviewer', async () => {
    installReactionGeometry();
    const scenario = getProductConversationScenario('inline-message-reactions');
    const { container } = render(<ProductConversationFixture scenario={scenario} />);
    const draft = await screen.findByPlaceholderText('Type a message...');
    await waitFor(() => expect(draft).toHaveValue('Let’s keep the first version focused.'));
    const send = vi.spyOn(api, 'sendMessage');
    for (const [messageId, reaction] of [
      ['reaction-answer-older', 'Preserve this guarantee.'],
      ['reaction-answer', 'Strong idea; test deterministic state patterns.'],
    ]) {
      const paragraph = await waitFor(() => {
        const found = container.querySelector(`[data-inline-reaction-message="${messageId}"] .agent-text-block p`);
        expect(found).not.toBeNull();
        return found!;
      });
      fireEvent.pointerDown(paragraph, { pointerType: 'touch' });
      const range = document.createRange();
      range.selectNodeContents(paragraph);
      window.getSelection()!.removeAllRanges();
      window.getSelection()!.addRange(range);
      fireEvent(document, new Event('selectionchange'));
      const dock = await screen.findByRole('region', { name: 'Docked reaction' });
      const reactionInput = screen.getByRole('textbox', { name: 'Your reaction' });
      expect(dock).toBeInTheDocument();
      expect(reactionInput).not.toHaveFocus();
      fireEvent.change(reactionInput, { target: { value: reaction } });
      fireEvent.click(screen.getByRole('button', { name: 'Add to message' }));
    }
    expect(draft).toHaveValue('Let’s keep the first version focused.');
    fireEvent.click(screen.getByRole('button', { name: /^2 notes attached/ }));
    expect(screen.getByRole('button', { name: 'Edit annotation 2' })).toHaveTextContent('Strong idea; test deterministic state patterns.');
    fireEvent.click(screen.getByRole('button', { name: 'Edit annotation 1' }));
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toHaveValue('Preserve this guarantee.');
    fireEvent.change(screen.getByRole('textbox', { name: 'Annotation 1 comment' }), { target: { value: 'Preserve this guarantee, including cancellation.' } });
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toHaveValue('Preserve this guarantee, including cancellation.');
    expect(send).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    fireEvent.click(screen.getAllByRole('button', { name: 'Open message reviewer' })[0]!);
    const viewer = await screen.findByRole('dialog', { name: 'Message viewer: Agent message #2' });
    expect(viewer).toHaveTextContent('Preserve the user’s draft and every completed tool result.');
    expect(screen.getByRole('button', { name: 'Add note to line 1' })).toBeInTheDocument();
    send.mockRestore();
    window.getSelection()?.removeAllRanges();
  }, 15_000);

  it.each(['before-acceptance', 'after-acceptance', 'unacknowledged'] as const)('restores an annotation only if delivery failed %s', async sendFailure => {
    installReactionGeometry();
    const scenario = { ...getProductConversationScenario('inline-message-reactions'), sendFailure };
    const { container } = render(<ProductConversationFixture scenario={scenario} />);
    const draft = await screen.findByPlaceholderText('Type a message...');
    await waitFor(() => expect(draft).toHaveValue('Let’s keep the first version focused.'));
    const paragraph = await waitFor(() => {
      const element = container.querySelector('[data-inline-reaction-message="reaction-answer"] .agent-text-block p');
      expect(element).not.toBeNull();
      return element!;
    });
    fireEvent.pointerDown(paragraph, { pointerType: 'touch' });
    const range = document.createRange();
    range.selectNodeContents(paragraph);
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(range);
    fireEvent(document, new Event('selectionchange'));
    const reaction = await screen.findByRole('textbox', { name: 'Your reaction' });
    fireEvent.change(reaction, { target: { value: 'Acceptance race regression' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add to message' }));
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    if (sendFailure !== 'before-acceptance') {
      await waitFor(() => expect(screen.queryByRole('button', { name: /notes? attached/ })).not.toBeInTheDocument());
      expect(draft).toHaveValue('');
      if (sendFailure === 'unacknowledged') {
        expect(await screen.findAllByRole('button', { name: 'Retry' })).not.toHaveLength(0);
        expect(JSON.parse(localStorage.getItem('phoenix:queue:reaction-work')!)).toHaveLength(1);
        act(() => window.dispatchEvent(new Event('product-conversation-fixture-acknowledge-last-send')));
      }
      await waitFor(() => expect(screen.queryByRole('button', { name: 'Retry' })).not.toBeInTheDocument());
      expect(screen.queryByRole('button', { name: /notes? attached/ })).not.toBeInTheDocument();
      expect(draft).toHaveValue('');
    } else {
      await screen.findByText('Fixture expansion rejected');
      fireEvent.click(screen.getByRole('button', { name: /^1 note attached/ }));
      expect(screen.getByRole('button', { name: 'Edit annotation 1' })).toHaveTextContent('Acceptance race regression');
      expect(draft).toHaveValue('Let’s keep the first version focused.');
    }
    window.getSelection()?.removeAllRanges();
  });

  it('returns a retained reaction through the production older-history loader after the source cache is lost', async () => {
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (this: HTMLElement) {
      return this.id === 'messages' ? 800 : 0;
    });
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      return new DOMRect(0, 0, 390, this.id === 'messages' ? 800 : 120);
    });
    Object.defineProperty(Range.prototype, 'getBoundingClientRect', {
      configurable: true,
      value: () => new DOMRect(20, 100, 230, 30),
    });
    const originalSnapshot = InlineReactionStore.prototype.getSnapshot;
    const observedStores = new Set<InlineReactionStore>();
    vi.spyOn(InlineReactionStore.prototype, 'getSnapshot').mockImplementation(function (this: InlineReactionStore, key) {
      observedStores.add(this);
      return originalSnapshot.call(this, key);
    });
    const base = getProductConversationScenario('inline-message-reactions');
    const snapshot = base.snapshot!;
    const scenario = {
      ...base,
      snapshot: { ...snapshot, segments: snapshot.segments.slice(1), has_older: true, before: 'reaction-page' },
      olderSnapshot: { ...snapshot, segments: snapshot.segments.slice(0, 1), has_older: false, before: null },
    };
    const { container } = render(<ProductConversationFixture scenario={scenario} />);
    await screen.findByPlaceholderText('Type a message...');
    await waitFor(() => expect(observedStores.size).toBe(1));
    const reactionStore = [...observedStores][0]!;
    expect(container.querySelector('[data-inline-reaction-message="reaction-answer-older"]')).toBeNull();
    const quote = 'Preserve the user’s draft';
    act(() => {
      reactionStore.dispatch(snapshot.product_conversation_id, { type: 'select', presentation: 'floating', source: {
        messageId: 'reaction-answer-older', sequenceId: 2,
        occurrenceToken: 'reaction-history:reaction-answer-older', quote,
        textAnchor: {
          start: { fragmentId: 'agent-text-0', offset: 0 },
          end: { fragmentId: 'agent-text-0', offset: quote.length },
        },
      } });
      reactionStore.dispatch(snapshot.product_conversation_id, { type: 'edit', body: 'Keep this guarantee.' });
    });
    const fetchSnapshot = vi.spyOn(api, 'getProductConversationHistorySnapshot');
    const returnButton = await screen.findByRole('button', { name: /Return to passage/ });
    await act(async () => { fireEvent.click(returnButton); });
    await waitFor(() => expect(container.querySelector('[data-inline-reaction-message="reaction-answer-older"]')).not.toBeNull());
    await act(async () => { await new Promise<void>(resolve => requestAnimationFrame(() => resolve())); });
    const input = await screen.findByRole('textbox', { name: 'Your reaction' }, {
      // The pill is portaled after the transcript, past where the DOM dump truncates.
      onTimeout: (error) => {
        const pill = document.querySelector('.reaction-pill');
        error.message = `reaction pill at timeout: ${pill?.outerHTML ?? 'not rendered'}\n\n${error.message}`;
        return error;
      },
    });
    expect(input).toHaveValue('Keep this guarantee.');
    expect(input).not.toHaveFocus();
    expect(fetchSnapshot).toHaveBeenCalledWith('fixture-product-conversation', expect.objectContaining({ before: 'reaction-page' }));
    await waitFor(() => expect(window.getSelection()?.toString()).toBe(quote));
    expect(container.querySelector('[data-inline-reaction-message="reaction-answer-older"]')).not.toBeNull();
    window.getSelection()?.removeAllRanges();
  });

  it('makes the active transcript the bounded flex owner instead of inheriting .view.active block layout', () => {
    const activeTranscriptRule = productConversationCss.match(/\.product-conversation-page__transcript\.view\.active\s*{([^}]*)}/s)?.[1];

    expect(activeTranscriptRule).toMatch(/display:\s*flex/);
    expect(activeTranscriptRule).toMatch(/flex-direction:\s*column/);
    expect(activeTranscriptRule).toMatch(/min-height:\s*0/);
    expect(activeTranscriptRule).toMatch(/overflow:\s*hidden/);
  });

  it('renders the real aggregate transcript and latest-row ordinary composer runtime', async () => {
    const scenario = getProductConversationScenario('desktop-multi-segment-qa-work');
    const { container } = render(<ProductConversationFixture scenario={scenario} />);

    await waitFor(() => {
      expect(container.querySelector(`[data-product-conversation-fixture-ready="${scenario.id}"]`)).not.toBeNull();
    });

    expect(screen.getByTestId('product-conversation-page')).toBeInTheDocument();
    expect(container.querySelectorAll('#chat-view')).toHaveLength(1);
    expect(container.querySelector('[data-testid="product-conversation-transcript"]')).not.toBeNull();
    expect(container.querySelectorAll('#app')).toHaveLength(0);
    expect(container.querySelector('.embedded-conversation-shell')).not.toBeNull();
    expect(container.querySelector('[data-testid="product-conversation-composer"]')).not.toBeNull();
    expect(screen.getByRole('heading', { name: 'Product Alpha' })).toBeInTheDocument();
    expect(screen.getByTestId('product-conversation-source')).toHaveTextContent('Approved task from source conversation');
    expect(screen.getByTestId('product-conversation-work')).not.toHaveAttribute('open');
    expect(screen.getByRole('button', { name: 'Recall' })).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByRole('dialog', { name: 'Recall' })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Recall' }));
    expect(await screen.findByText('Which invariants carried across the whole conversation?')).toBeInTheDocument();
    expect(screen.getByTestId('product-conversation-composer')).toBeInTheDocument();

    expect(container).not.toHaveTextContent('Presentation');
    expect(container).not.toHaveTextContent('Q&A history');
    expect(container).not.toHaveTextContent('Aggregate diagnostics');
  });

  it.each([
    ['mobile-context-exhausted', 'Context Window Full'],
    ['awaiting-continuation', 'Compacting conversation...'],
  ] as const)('mounts latest-row continuation presentation for %s', async (scenarioId, expectedText) => {
    const scenario = getProductConversationScenario(scenarioId);
    const { container } = render(<ProductConversationFixture scenario={scenario} />);

    await waitFor(() => {
      expect(container.querySelector(`[data-product-conversation-fixture-ready="${scenario.id}"]`)).not.toBeNull();
    });

    expect(screen.getByText(expectedText)).toBeInTheDocument();
    if (scenarioId === 'mobile-context-exhausted') {
      expect(screen.getByRole('button', { name: 'Continue' })).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Edit first' })).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Copy handoff' })).toBeInTheDocument();
    }
  });

  it('restores mutable API hooks after unmount', async () => {
    const scenario = getProductConversationScenario('mobile-open');
    const originalGetSnapshot = api.getProductConversationHistorySnapshot;
    const originalGetPrStatus = api.getPrStatus;
    const originalGetChain = api.getChain;
    const originalSubmitChainQuestion = api.submitChainQuestion;
    const originalGetRoute = api.getConversationRoute;
    const originalGetRouteBySlug = api.getConversationRouteBySlug;
    const originalGetConversation = api.getConversation;
    const { container, unmount } = render(<ProductConversationFixture scenario={scenario} />);

    await waitFor(() => {
      expect(container.querySelector(`[data-product-conversation-fixture-ready="${scenario.id}"]`)).not.toBeNull();
    });

    expect(api.getProductConversationHistorySnapshot).not.toBe(originalGetSnapshot);
    expect(api.getPrStatus).not.toBe(originalGetPrStatus);
    expect(api.getChain).not.toBe(originalGetChain);
    expect(api.submitChainQuestion).not.toBe(originalSubmitChainQuestion);
    expect(api.getConversationRoute).not.toBe(originalGetRoute);
    expect(api.getConversationRouteBySlug).not.toBe(originalGetRouteBySlug);
    expect(api.getConversation).not.toBe(originalGetConversation);

    unmount();

    expect(api.getProductConversationHistorySnapshot).toBe(originalGetSnapshot);
    expect(api.getPrStatus).toBe(originalGetPrStatus);
    expect(api.getChain).toBe(originalGetChain);
    expect(api.submitChainQuestion).toBe(originalSubmitChainQuestion);
    expect(api.getConversationRoute).toBe(originalGetRoute);
    expect(api.getConversationRouteBySlug).toBe(originalGetRouteBySlug);
    expect(api.getConversation).toBe(originalGetConversation);
  });
});
