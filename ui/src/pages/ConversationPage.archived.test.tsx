import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { useEffect, useRef } from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom';
import { ConversationPage, EmbeddedConversationPage } from './ConversationPage';
import { resolveOwnedConversationTarget } from '../conversation/conversationNavigation';
import { DesktopLayout } from '../components/DesktopLayout';
import { OPEN_MESSAGE_VIEWER_EVENT } from '../components/MessageContextMenu';
import { ConversationContext } from '../conversation/ConversationContext';
import { DraftContext } from '../conversation/DraftContext';
import { ConversationStore, type InitPayload, type SSEAction } from '../conversation';
import { DraftStore } from '../conversation/DraftStore';
import { api, ApiResponseError, ExpansionError, type Conversation, type Message, type ProductConversationSnapshotView } from '../api';
import { ConversationReadinessProvider } from '../contexts/ConversationReadinessContext';
import { useConversationReadiness } from '../contexts/useConversationReadiness';
import { FocusScopeProvider, useFocusScopeCommands } from '../hooks/useFocusScope';
import { cacheDB } from '../cache';

const viewportFlags = vi.hoisted(() => ({ isDesktop: true, isWideDesktop: true }));
const promptTests = vi.hoisted(() => ({ useRealNavStack: false, lastRefresh: undefined as (() => void) | undefined }));

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api');
  return {
    ...actual,
    api: {
      ...actual.api,
      getConversation: vi.fn(),
      cancelConversation: vi.fn<typeof actual.api.cancelConversation>(),
      getConversationBySlug: vi.fn(),
      getConversationRoute: vi.fn(),
      getConversationRouteBySlug: vi.fn(),
      getConversationMessagesBefore: vi.fn(),
      reconcileAcceptedMessages: vi.fn(),
      listConversations: vi.fn(() => Promise.resolve([])),
      listArchivedConversations: vi.fn(() => Promise.resolve([])),
      listProductConversations: vi.fn(() => Promise.resolve({ product_conversations: [] })),
      getProductConversationSnapshot: vi.fn(),
      getGlobalCoordinator: vi.fn(() => Promise.reject(new Error('No coordinator in this test'))),
      getModels: vi.fn(() => Promise.resolve([])),
      getPrStatus: vi.fn(() => Promise.resolve({ found: false })),
      getCredentialStatus: vi.fn(() => Promise.resolve('valid')),
      getConversationUsage: vi.fn(() => Promise.resolve({ total_tokens: 0, turns: [] })),
      getConversationSlug: vi.fn(),
      continueConversation: vi.fn(),
      handoffCandidates: vi.fn(() => Promise.resolve([])),
      reviewHandoff: vi.fn(),
      triggerContinuation: vi.fn(() => Promise.resolve({ success: true })),
      getSystemPrompt: vi.fn(() => Promise.resolve('')),
      getWorkScopeInventory: vi.fn(() => Promise.resolve({ bash: [], tmux: null, browser: null })),
      getConversationTaskCount: vi.fn(() => Promise.resolve({ active: 0, closed: 0, blocked: 0, current: false })),
      getConversationGitStatus: vi.fn(() => Promise.resolve({ kind: 'unavailable', reason: 'No git status in test' })),
      getLlmLanguageSetting: vi.fn(() => Promise.resolve({ language: 'en' })),
      getVersion: vi.fn(() => Promise.resolve({ version: 'test' })),
    },
  };
});

vi.mock('../cache', () => ({
  cacheDB: {
    getConversation: vi.fn(() => Promise.resolve(null)),
    getConversationBySlug: vi.fn(() => Promise.resolve(null)),
    getAllConversations: vi.fn(() => Promise.resolve([])),
    syncConversations: vi.fn(() => Promise.resolve()),
    putConversation: vi.fn(() => Promise.resolve()),
  },
}));

type ConnectionOptions = {
  conversationId?: string;
  dispatch: (action: SSEAction) => void;
  onValidatedInit?: (payload: InitPayload) => void;
  onValidatedSteeringQueued?: (messageId: string) => void;
};

const authoritativeConversations = new Map<string, Conversation>();
const authoritativeMessages = new Map<string, Message[]>();

function makeConnectionInit(conversation: Conversation): InitPayload {
  return {
    conversation,
    messages: (authoritativeMessages.get(conversation.id) ?? [historyMessage]).map((message) => ({ ...message, conversation_id: conversation.id })),
    opening: null, steeringMessages: [],
    phase: conversation.state ?? { type: 'idle' },
    contextWindow: { used: 0 },
    transcriptGeneration: conversation.transcript_generation ?? 1,
    streamIncarnation: 'test-stream',
    lastAppliedEventSeq: 0,
    pendingAnchorSequenceId: 0,
    pendingEvents: [],
    pendingTruncated: false,
    transcriptCoverage: 'complete',
    subAgentActivity: [],
  };
}

function useConnectedConnection(options: ConnectionOptions) {
  const { conversationId: connectedConversationId, onValidatedInit } = options;
  const validatedInitRef = useRef(onValidatedInit);
  validatedInitRef.current = onValidatedInit;
  useEffect(() => {
    if (!connectedConversationId) return;
    const conversation = authoritativeConversations.get(connectedConversationId)
      ?? makeConversation({ id: connectedConversationId });
    validatedInitRef.current?.(makeConnectionInit(conversation));
  }, [connectedConversationId]);
  return { state: 'connected' as const, attempt: 0, nextRetryIn: null, retryNow: vi.fn() };
}

function useManuallyDrivenConnection() {
  return { state: 'connected' as const, attempt: 0, nextRetryIn: null, retryNow: vi.fn() };
}

const hooksMockState = vi.hoisted(() => ({
  useConnection: vi.fn(),
}));

vi.mock('../hooks', async () => {
  const actual = await vi.importActual<typeof import('../hooks')>('../hooks');
  return {
    ...actual,
    useConnection: hooksMockState.useConnection,
    useIsDesktop: () => viewportFlags.isDesktop,
    useIsWideDesktop: () => viewportFlags.isWideDesktop,
  };
});

vi.mock('../components/ConversationNavStack', async () => {
  const actual = await vi.importActual<typeof import('../components/ConversationNavStack')>('../components/ConversationNavStack');
  return { ConversationNavStack: (props: {
    messages: Message[];
    hasOlderMessages?: boolean;
    onLoadOlderMessages?: () => void;
    loadingOlderMessages?: boolean;
    transcriptPositioning?: {
      kind: 'idle';
      view?: { conversationId: string; generation: number; transcriptGeneration: number };
    } | {
      kind: 'positioning';
      command: { kind: string; token: number };
      view?: { conversationId: string; generation: number; transcriptGeneration: number };
    };
    olderHistoryError?: string | null;
    onSystemPromptExpand?: (() => void) | undefined;
  }) => {
    if (promptTests.useRealNavStack) {
      promptTests.lastRefresh = props.onSystemPromptExpand;
      return <actual.ConversationNavStack {...props as React.ComponentProps<typeof actual.ConversationNavStack>} />;
    }
    const { messages, hasOlderMessages, onLoadOlderMessages, loadingOlderMessages, transcriptPositioning, olderHistoryError } = props;
    return (
      <div>
        <div data-testid="message-history">
          {messages.map((message) => {
            const content = message.content as { text?: string } | { type?: string; text?: string }[];
            const rendered = Array.isArray(content)
              ? content.find((block) => block.type === 'text')?.text
              : content?.text;
            return <div key={message.message_id}>{rendered}</div>;
          })}
        </div>
        <div data-testid="history-message-count">{messages.length}</div>
        <div data-testid="history-has-older">{hasOlderMessages ? 'yes' : 'no'}</div>
        {hasOlderMessages && onLoadOlderMessages && (
          <button type="button" onClick={() => onLoadOlderMessages()}>
            Load older messages
          </button>
        )}
        <div data-testid="history-loading">{loadingOlderMessages ? 'loading' : 'idle'}</div>
        <div data-testid="history-scroll-command">
          {transcriptPositioning?.kind === 'positioning'
            ? `${transcriptPositioning.command.kind}:${transcriptPositioning.command.token}`
            : 'none'}
        </div>
        <div data-testid="history-transcript-generation">{transcriptPositioning?.view?.transcriptGeneration ?? 'none'}</div>
        {olderHistoryError && <div role="alert">{olderHistoryError}</div>}
      </div>
    );
  } };
});

vi.mock('../components/TerminalPanel', () => ({
  TerminalPanel: () => <div data-testid="terminal-panel">terminal</div>,
}));

vi.mock('../components/WorkActions', () => ({
  WorkControlBar: () => <div data-testid="work-control-bar">work actions</div>,
}));

vi.mock('../components/FileExplorer/FileTree', () => ({
  FileTree: ({ rootPath }: { rootPath: string }) => <div data-testid="file-tree">{rootPath}</div>,
}));

const slug = 'archived-idle';
const conversationId = 'conv-archived';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

function makeConversation(overrides: Partial<Conversation> = {}): Conversation {
  return {
    id: conversationId,
    slug,
    model: 'claude-3-5-sonnet',
    cwd: '/repo/project',
    created_at: '2024-01-01T00:00:00Z',
    updated_at: '2024-01-01T00:00:01Z',
    message_count: 1,
    transcript_generation: 1,
    state: { type: 'idle' },
    archived: false,
    browser_session_active: false,
    terminal_uses_tmux: false,
    worktree_path: '/repo/.phoenix/worktrees/conv-archived',
    work_scope_key: 'worktree:/repo/.phoenix/worktrees/conv-archived',
    conv_mode_label: 'Explore',
    ...overrides,
  } as Conversation;
}

const historyMessage: Message = {
  event_presentation: null,
  message_id: 'm1',
  sequence_id: 1,
  conversation_id: conversationId,
  message_type: 'user',
  content: { text: 'keep this history visible' },
  created_at: '2024-01-01T00:00:01Z',
};

const catchUpMessage: Message = {
  event_presentation: null,
  message_id: 'm2',
  sequence_id: 2,
  conversation_id: conversationId,
  message_type: 'agent',
  content: [{ type: 'text', text: 'incremental catch-up arrived' }],
  created_at: '2024-01-01T00:00:02Z',
};

function LocationProbe() {
  const location = useLocation();
  return <output data-testid="route-location">{location.pathname}{location.search}{location.hash}</output>;
}

function PersistentFocusScope() {
  const { pushScope, popScope } = useFocusScopeCommands();
  useEffect(() => {
    pushScope('persistent-test-scope');
    return () => popScope('persistent-test-scope');
  }, [pushScope, popScope]);
  return null;
}

function InterveningFocusScope() {
  const { pushScope, popScope } = useFocusScopeCommands();
  return <>
    <button onClick={(event) => { pushScope('command-palette'); event.currentTarget.focus(); }}>open owner</button>
    <button onClick={() => popScope('command-palette')}>close owner</button>
  </>;
}

function renderPage(
  conversation: Conversation,
  routeSegment: string = conversation.slug,
  initialSearch = '',
  routePrefix: '/c' | '/global' = '/c',
  activeFocusScope = false,
  messages: Message[] = [historyMessage],
  mutationEnabled = true,
) {
  authoritativeConversations.set(conversation.id, conversation);
  authoritativeMessages.set(conversation.id, messages);
  const store = new ConversationStore();
  store.dispatch(conversation.slug, {
    type: 'set_initial_data',
    conversationId: conversation.id,
    conversation,
    messages: messages.map((message) => ({ ...message, conversation_id: conversation.id })),
    phase: conversation.state ?? { type: 'idle' },
    contextWindow: { used: 0 },
    transcriptGeneration: conversation.transcript_generation ?? 1,
  });

  vi.mocked(api.getConversation).mockResolvedValue({
    conversation,
    messages,
    agent_working: false,
    presentation_mode: 'idle',
    context_window_size: 0,
  });
  vi.mocked(api.getConversationBySlug).mockResolvedValue({
    conversation,
    messages,
    agent_working: false,
    presentation_mode: 'idle',
    context_window_size: 0,
  });
  vi.mocked(api.getConversationRoute).mockResolvedValue({
    id: conversation.id,
    slug: conversation.slug,
  });
  vi.mocked(api.getConversationRouteBySlug).mockResolvedValue({
    id: conversation.id,
    slug: conversation.slug,
  });

  const draftStore = new DraftStore();
  const page = () => (
    <ConversationContext.Provider value={store}>
      <DraftContext.Provider value={draftStore}>
        <FocusScopeProvider>
          <InterveningFocusScope />
          <ConversationReadinessProvider>
            <MemoryRouter initialEntries={[`${routePrefix}/${routeSegment}${initialSearch}`]}>
              <Routes>
                <Route
                  path={`${routePrefix}/:slug`}
                  element={<>{activeFocusScope && <PersistentFocusScope />}<DesktopLayout>{mutationEnabled ? <ConversationPage routePrefix={routePrefix} /> : <EmbeddedConversationPage slug={conversation.slug} routePrefix={routePrefix} mutationEnabled={false} suppressCanonicalization />}</DesktopLayout><LocationProbe /></>}
                />
              </Routes>
            </MemoryRouter>
          </ConversationReadinessProvider>
        </FocusScopeProvider>
      </DraftContext.Provider>
    </ConversationContext.Provider>
  );
  const view = render(page());

  return { store, ...view, rerenderPage: () => view.rerender(page()) };
}

beforeEach(() => {
  vi.mocked(api.getProductConversationSnapshot).mockRejectedValue(new ApiResponseError('Not found', 404));
});

afterEach(() => {
  viewportFlags.isDesktop = true;
  viewportFlags.isWideDesktop = true;
  promptTests.useRealNavStack = false;
  promptTests.lastRefresh = undefined;
  authoritativeConversations.clear();
  authoritativeMessages.clear();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  hooksMockState.useConnection.mockImplementation(useConnectedConnection);
  localStorage.clear();
});

hooksMockState.useConnection.mockImplementation(useConnectedConnection);

function LiveReadinessProbe({ conversationId }: { conversationId: string }) {
  const { setConversationReadiness } = useConversationReadiness();
  useEffect(() => {
    setConversationReadiness({ conversationId, confirmedLive: true });
    return () => setConversationReadiness({ conversationId: null, confirmedLive: false });
  }, [conversationId, setConversationReadiness]);
  return null;
}

function renderProductLayout(conversation: Conversation, route: string) {
  const store = new ConversationStore();
  store.dispatch(conversation.slug, {
    type: 'set_initial_data', conversationId: conversation.id, conversation,
    messages: [], phase: { type: 'idle' }, contextWindow: { used: 0 }, transcriptGeneration: 1,
  });
  return {
    store,
    ...render(
      <ConversationContext.Provider value={store}>
        <ConversationReadinessProvider>
          <MemoryRouter initialEntries={[route]}>
            <DesktopLayout><LiveReadinessProbe conversationId={conversation.id} /></DesktopLayout>
          </MemoryRouter>
        </ConversationReadinessProvider>
      </ConversationContext.Provider>,
    ),
  };
}

describe('live work-scope load admission in DesktopLayout', () => {
  const scopeKey = 'work:attached-1';
  const inventory = (key: string) => ({ scope_key: key, bash: [], tmux: null, browser: null });
  const loadRequests = (fetchMock: ReturnType<typeof vi.fn>) => fetchMock.mock.calls
    .filter(([url]) => String(url).includes('/load?'));
  const productSnapshot = (member: string, product = 'product-1') => ({
    product_conversation_id: product,
    requested_transcript_row_id: member,
    latest_transcript_row_id: 'latest-transcript',
  }) as ProductConversationSnapshotView;
  beforeEach(() => {
    vi.mocked(api.getWorkScopeInventory).mockImplementation(async (key) => inventory(key));
  });

  const mockLoadFetch = () => {
    const fetchMock = vi.fn((url: string) => {
      if (!url.startsWith('/api/work-scope/') || !url.includes('/load?')) {
        throw new Error(`Unexpected request: ${url}`);
      }
      return Promise.resolve({ ok: true, json: async () => ({
        scope_key: scopeKey, measurement_basis: 'live_tracked_bash_groups', sampled_at: new Date().toISOString(), live_jobs: 0,
        cpu_cores_latest: null, cpu_sampled_at: null,
        cpu_one_minute: { average_cores: null, sampled_seconds: 0 },
        cpu_five_minutes: { average_cores: null, sampled_seconds: 0 },
        cpu_fifteen_minutes: { average_cores: null, sampled_seconds: 0 },
        memory_bytes: null, process_count: null,
      }) });
    });
    vi.stubGlobal('fetch', fetchMock);
    return fetchMock;
  };

  it('loads once after the server-admitted initial inventory while the idle atom remains null', async () => {
    const fetchMock = mockLoadFetch();
    const inventoryResponse = deferred<ReturnType<typeof inventory>>();
    vi.mocked(api.getWorkScopeInventory).mockReturnValue(inventoryResponse.promise);
    renderPage(makeConversation({ work_scope_key: scopeKey, conv_mode_label: 'Explore' }));
    await screen.findByText('keep this history visible');
    expect(loadRequests(fetchMock)).toHaveLength(0);
    await act(async () => { inventoryResponse.resolve(inventory(scopeKey)); });
    await waitFor(() => expect(loadRequests(fetchMock)).toHaveLength(1));
    expect(loadRequests(fetchMock)[0]?.[0]).toBe(`/api/work-scope/work%3Aattached-1/load?conversation_id=${conversationId}`);
  });

  it('rejects a mismatched initial inventory response without querying load', async () => {
    const fetchMock = mockLoadFetch();
    vi.mocked(api.getWorkScopeInventory).mockResolvedValue(inventory('work:other'));
    renderPage(makeConversation({ work_scope_key: scopeKey, conv_mode_label: 'Explore' }));
    await screen.findByText('keep this history visible');
    await waitFor(() => expect(api.getWorkScopeInventory).toHaveBeenCalledWith(scopeKey, conversationId));
    expect(loadRequests(fetchMock)).toHaveLength(0);
  });

  it('rejects an explicitly mismatched atom even when the initial inventory matches', async () => {
    const fetchMock = mockLoadFetch();
    const inventoryResponse = deferred<ReturnType<typeof inventory>>();
    vi.mocked(api.getWorkScopeInventory).mockReturnValue(inventoryResponse.promise);
    const { store } = renderPage(makeConversation({ work_scope_key: scopeKey }));
    await screen.findByText('keep this history visible');
    act(() => { store.dispatch(slug, { type: 'sse_work_scope_update', sequenceId: 1, inventory: inventory('work:other') }); });
    await act(async () => { inventoryResponse.resolve(inventory(scopeKey)); });
    expect(loadRequests(fetchMock)).toHaveLength(0);
  });

  it('queries on the canonical product route after its latest transcript receives exact initial inventory', async () => {
    const fetchMock = mockLoadFetch();
    vi.mocked(api.getProductConversationSnapshot).mockResolvedValue(productSnapshot('latest-transcript'));
    const conversation = makeConversation({ id: 'latest-id', slug: 'latest-transcript', work_scope_key: scopeKey, conv_mode_label: 'Explore' });
    renderProductLayout(conversation, '/product-conversations/product-1');
    await waitFor(() => expect(api.getProductConversationSnapshot).toHaveBeenCalledWith('product-1', { message_limit: 1 }));
    await waitFor(() => expect(loadRequests(fetchMock)).toHaveLength(1));
    expect(loadRequests(fetchMock)[0]?.[0]).toBe(`/api/work-scope/work%3Aattached-1/load?conversation_id=${conversation.id}`);
  });

  it('keeps a pinned historical transcript inert even if its cached state claims live readiness and inventory', async () => {
    const fetchMock = mockLoadFetch();
    vi.mocked(api.getProductConversationSnapshot).mockImplementation(async (id) => productSnapshot(id === 'historical-row' ? 'historical-row' : 'latest-transcript'));
    const conversation = makeConversation({ id: 'historical-id', slug: 'historical-row', work_scope_key: scopeKey });
    const { store } = renderProductLayout(conversation, '/product-conversations/product-1?source_transcript=historical-row');
    act(() => { store.dispatch(conversation.slug, { type: 'sse_work_scope_update', sequenceId: 1, inventory: inventory(scopeKey) }); });
    await waitFor(() => expect(api.getProductConversationSnapshot).toHaveBeenCalledWith('historical-row', { message_limit: 1 }));
    expect(loadRequests(fetchMock)).toHaveLength(0);
  });

  it('does not query on the canonical product route with a mismatched attached atom', async () => {
    const fetchMock = mockLoadFetch();
    const inventoryResponse = deferred<ReturnType<typeof inventory>>();
    vi.mocked(api.getWorkScopeInventory).mockReturnValue(inventoryResponse.promise);
    vi.mocked(api.getProductConversationSnapshot).mockResolvedValue(productSnapshot('latest-transcript'));
    const conversation = makeConversation({ id: 'latest-id', slug: 'latest-transcript', work_scope_key: scopeKey });
    const { store } = renderProductLayout(conversation, '/product-conversations/product-1');
    act(() => { store.dispatch(conversation.slug, { type: 'sse_work_scope_update', sequenceId: 1, inventory: inventory('work:other') }); });
    await waitFor(() => expect(api.getProductConversationSnapshot).toHaveBeenCalledWith('product-1', { message_limit: 1 }));
    await act(async () => { inventoryResponse.resolve(inventory(scopeKey)); });
    expect(loadRequests(fetchMock)).toHaveLength(0);
  });

  it('keeps archived and replay surfaces out of live load even with a matching inventory', async () => {
    const fetchMock = mockLoadFetch();
    const archived = renderPage(makeConversation({ work_scope_key: scopeKey, archived: true }));
    act(() => { archived.store.dispatch(slug, { type: 'sse_work_scope_update', sequenceId: 1, inventory: inventory(scopeKey) }); });
    await screen.findByText('keep this history visible');
    expect(loadRequests(fetchMock)).toHaveLength(0);
  });
});

describe('ConversationPage system prompt preview', () => {
  beforeEach(() => {
    promptTests.useRealNavStack = true;
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('Network unavailable in test')));
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.mocked(api.getSystemPrompt).mockReset().mockResolvedValue('');
  });

  it('loads initially and refreshes on every expansion without accepting older responses', async () => {
    const older = deferred<string>();
    const newer = deferred<string>();
    vi.mocked(api.getSystemPrompt)
      .mockResolvedValueOnce('initial preview')
      .mockReturnValueOnce(older.promise)
      .mockReturnValueOnce(newer.promise);
    const { store, container } = renderPage(makeConversation());
    await waitFor(() => expect(store.getSnapshot(slug).systemPrompt).toBe('initial preview'));
    expect(api.getSystemPrompt).toHaveBeenCalledTimes(1);
    const toggle = await screen.findByRole('button', { name: 'System prompt preview' });
    const block = container.querySelector('.system-prompt-block');
    fireEvent.click(toggle);
    expect(screen.getByText('initial preview')).toBeInTheDocument();
    fireEvent.click(toggle);
    expect(api.getSystemPrompt).toHaveBeenCalledTimes(2);
    fireEvent.click(toggle);
    expect(api.getSystemPrompt).toHaveBeenCalledTimes(3);
    await act(async () => newer.resolve('new preview'));
    expect(screen.getByText('new preview')).toBeInTheDocument();
    expect(container.querySelector('.system-prompt-block')).toBe(block);
    await act(async () => older.resolve('obsolete preview'));
    expect(store.getSnapshot(slug).systemPrompt).toBe('new preview');
    expect(screen.queryByText('obsolete preview')).not.toBeInTheDocument();
    expect(container.querySelector('.system-prompt-block')).toBe(block);
  });

  it('shows an initial failure and retries on expansion', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const retry = deferred<string>();
    vi.mocked(api.getSystemPrompt)
      .mockRejectedValueOnce(new Error('unavailable'))
      .mockReturnValueOnce(retry.promise);
    const { store, container } = renderPage(makeConversation());
    await waitFor(() => expect(console.warn).toHaveBeenCalledWith('Failed to load system prompt:', expect.any(Error)));
    expect(await screen.findByText('Could not load system prompt preview.')).toBeInTheDocument();
    expect(store.getSnapshot(slug).systemPrompt).toBeNull();
    const block = container.querySelector('.system-prompt-block');
    fireEvent.click(screen.getByRole('button', { name: 'System prompt preview' }));
    expect(screen.getByText('Loading system prompt preview…')).toHaveAttribute('role', 'status');
    expect(screen.queryByText('Could not load system prompt preview.')).not.toBeInTheDocument();
    expect(container.querySelector('.system-prompt-block')).toBe(block);
    await act(async () => retry.resolve('recovered preview'));
    expect(screen.getByText('recovered preview')).toBeInTheDocument();
    expect(screen.queryByText('Could not load system prompt preview.')).not.toBeInTheDocument();
    expect(container.querySelector('.system-prompt-block')).toBe(block);
  });

  it('keeps the last preview and rejects older results when a newer refresh fails', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const older = deferred<string>();
    const newer = deferred<string>();
    vi.mocked(api.getSystemPrompt)
      .mockResolvedValueOnce('last preview')
      .mockReturnValueOnce(older.promise)
      .mockReturnValueOnce(newer.promise);
    const { store } = renderPage(makeConversation());
    await waitFor(() => expect(store.getSnapshot(slug).systemPrompt).toBe('last preview'));
    const toggle = await screen.findByRole('button', { name: 'System prompt preview' });
    fireEvent.click(toggle);
    fireEvent.click(toggle);
    fireEvent.click(toggle);
    await act(async () => newer.reject(new Error('refresh failed')));
    expect(screen.getByText('Could not refresh system prompt preview; showing the last preview.')).toBeInTheDocument();
    expect(screen.getByText('last preview')).toBeInTheDocument();
    await act(async () => older.resolve('outdated preview'));
    expect(store.getSnapshot(slug).systemPrompt).toBe('last preview');
    expect(screen.queryByText('outdated preview')).not.toBeInTheDocument();
    expect(screen.getByText('Could not refresh system prompt preview; showing the last preview.')).toBeInTheDocument();
  });

  it('times out hung initial and retry requests, then recovers on re-expansion', async () => {
    vi.useFakeTimers();
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const initial = deferred<string>();
    const retry = deferred<string>();
    const recovered = deferred<string>();
    vi.mocked(api.getSystemPrompt)
      .mockReturnValueOnce(initial.promise)
      .mockReturnValueOnce(retry.promise)
      .mockReturnValueOnce(recovered.promise);
    const { store, unmount } = renderPage(makeConversation());
    await act(async () => {});
    const toggle = screen.getByRole('button', { name: 'System prompt preview' });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.getByText('Loading system prompt preview…')).toHaveAttribute('role', 'status');
    const firstSignal = vi.mocked(api.getSystemPrompt).mock.calls[0]![1]!;
    act(() => vi.advanceTimersByTime(14_999));
    expect(firstSignal.aborted).toBe(false);
    act(() => vi.advanceTimersByTime(1));
    expect(firstSignal.aborted).toBe(true);
    expect(screen.getByRole('alert')).toHaveTextContent('Could not load system prompt preview. Show to retry.');
    fireEvent.click(toggle);
    const retrySignal = vi.mocked(api.getSystemPrompt).mock.calls[1]![1]!;
    expect(screen.getByText('Loading system prompt preview…')).toHaveAttribute('role', 'status');
    await act(async () => initial.resolve('late initial'));
    expect(store.getSnapshot(slug).systemPrompt).toBeNull();
    act(() => vi.advanceTimersByTime(15_000));
    expect(retrySignal.aborted).toBe(true);
    expect(screen.getByRole('alert')).toHaveTextContent('Could not load system prompt preview. Hide and show to retry.');
    fireEvent.click(toggle);
    fireEvent.click(toggle);
    await act(async () => retry.resolve('late retry'));
    expect(screen.getByText('Loading system prompt preview…')).toHaveAttribute('role', 'status');
    await act(async () => recovered.resolve('recovered preview'));
    expect(screen.getByText('recovered preview')).toBeInTheDocument();
    expect(screen.queryByText('Loading system prompt preview…')).not.toBeInTheDocument();
    act(() => vi.advanceTimersByTime(15_000));
    expect(console.warn).toHaveBeenCalledTimes(2);
    unmount();
  });

  it('labels the last preview while refreshing and after a refresh times out', async () => {
    vi.mocked(api.getSystemPrompt).mockResolvedValueOnce('last preview');
    const { store, unmount } = renderPage(makeConversation());
    await waitFor(() => expect(store.getSnapshot(slug).systemPrompt).toBe('last preview'));
    vi.useFakeTimers();
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const older = deferred<string>();
    const newer = deferred<string>();
    vi.mocked(api.getSystemPrompt).mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
    const toggle = screen.getByRole('button', { name: 'System prompt preview' });
    fireEvent.click(toggle);
    expect(screen.getByText('last preview')).toBeInTheDocument();
    expect(screen.getByText('Refreshing system prompt preview; showing the last preview.')).toHaveAttribute('role', 'status');
    const olderSignal = vi.mocked(api.getSystemPrompt).mock.calls[1]![1]!;
    act(() => vi.advanceTimersByTime(10_000));
    fireEvent.click(toggle);
    fireEvent.click(toggle);
    const newerSignal = vi.mocked(api.getSystemPrompt).mock.calls[2]![1]!;
    expect(olderSignal.aborted).toBe(true);
    await act(async () => older.reject(new DOMException('Aborted', 'AbortError')));
    act(() => vi.advanceTimersByTime(5_000));
    expect(newerSignal.aborted).toBe(false);
    expect(screen.getByText('Refreshing system prompt preview; showing the last preview.')).toHaveAttribute('role', 'status');
    expect(console.warn).not.toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(10_000));
    expect(newerSignal.aborted).toBe(true);
    expect(screen.getByRole('alert')).toHaveTextContent('Could not refresh system prompt preview; showing the last preview.');
    expect(screen.getByText('last preview')).toBeInTheDocument();
    await act(async () => newer.resolve('late preview'));
    expect(store.getSnapshot(slug).systemPrompt).toBe('last preview');
    unmount();
  });

  it('aborts and ignores in-flight work on unmount', async () => {
    vi.useFakeTimers();
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const pending = deferred<string>();
    vi.mocked(api.getSystemPrompt).mockReturnValueOnce(pending.promise);
    const { store, unmount } = renderPage(makeConversation());
    await act(async () => {});
    const signal = vi.mocked(api.getSystemPrompt).mock.calls[0]![1]!;
    unmount();
    expect(signal.aborted).toBe(true);
    await act(async () => pending.reject(new DOMException('Aborted', 'AbortError')));
    act(() => vi.advanceTimersByTime(15_000));
    expect(store.getSnapshot(slug).systemPrompt).toBeNull();
    expect(console.warn).not.toHaveBeenCalled();
  });

  it('aborts and discards a response from a previous conversation', async () => {
    vi.useFakeTimers();
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    const previous = deferred<string>();
    const current = deferred<string>();
    vi.mocked(api.getSystemPrompt)
      .mockReturnValueOnce(previous.promise)
      .mockReturnValueOnce(current.promise);
    const { store, unmount } = renderPage(makeConversation());
    await act(async () => {});
    expect(api.getSystemPrompt).toHaveBeenCalledWith(conversationId, expect.any(AbortSignal));
    const previousSignal = vi.mocked(api.getSystemPrompt).mock.calls[0]![1]!;
    const previousRefresh = promptTests.lastRefresh;
    expect(previousRefresh).toBeDefined();
    const next = makeConversation({ id: 'conv-next' });
    authoritativeConversations.set(next.id, next);
    vi.mocked(api.getConversationRouteBySlug).mockResolvedValue({ id: next.id, slug });
    act(() => store.dispatch(slug, {
      type: 'set_initial_data', reset: true, conversationId: next.id, conversation: next,
      messages: [], phase: { type: 'idle' }, contextWindow: { used: 0 }, transcriptGeneration: 1,
    }));
    await act(async () => {});
    expect(api.getSystemPrompt).toHaveBeenCalledWith(next.id, expect.any(AbortSignal));
    expect(previousSignal.aborted).toBe(true);
    act(() => previousRefresh?.());
    expect(api.getSystemPrompt).toHaveBeenCalledTimes(2);
    await act(async () => current.resolve('current conversation preview'));
    expect(store.getSnapshot(slug).systemPrompt).toBe('current conversation preview');
    await act(async () => previous.resolve('previous conversation preview'));
    expect(store.getSnapshot(slug).systemPrompt).toBe('current conversation preview');
    act(() => vi.advanceTimersByTime(15_000));
    expect(console.warn).not.toHaveBeenCalled();
    unmount();
  });
});

describe('ConversationPage exact Stop', () => {
  it('keeps the sent Stop bound and reports a stale reply', async () => {
    const { api: actualApi } = await vi.importActual<typeof import('../api')>('../api');
    vi.mocked(api.cancelConversation)
      .mockImplementationOnce(actualApi.cancelConversation)
      .mockImplementationOnce(actualApi.cancelConversation);
    const delayedA = deferred<Response>();
    const sent: string[] = [];
    let activeOccurrence = '88:2';
    const originalFetch = globalThis.fetch;
    vi.stubGlobal('fetch', (input: RequestInfo | URL, init?: RequestInit) => {
      if (input !== `/api/conversations/${conversationId}/cancel`) return originalFetch(input, init);
      expect(init?.method).toBe('POST');
      expect(new Headers(init?.headers).get('Content-Type')).toBe('application/vnd.phoenix.exact-stop+json');
      const { expected_occurrence: occurrence } = JSON.parse(String(init?.body)) as { expected_occurrence: string };
      sent.push(occurrence);
      return occurrence === '88:2'
        ? delayedA.promise
        : Promise.resolve(Response.json({ ok: true, no_op: occurrence !== activeOccurrence }));
    });
    const { store } = renderPage(makeConversation({
      state: { type: 'llm_requesting', attempt: 1, stopOccurrence: activeOccurrence },
    }));
    fireEvent.click(await screen.findByRole('button', { name: /^Stop$/ }));
    expect(sent).toEqual(['88:2']);

    act(() => store.dispatch(slug, { type: 'sse_agent_done', sequenceId: 1 }));
    expect(screen.queryByRole('button', { name: /^Stop$/ })).not.toBeInTheDocument();
    activeOccurrence = '89:1';
    act(() => store.dispatch(slug, {
      type: 'sse_state_change', sequenceId: 2, stateUpdatedAt: Date.now(),
      phase: { type: 'llm_requesting', attempt: 1, stopOccurrence: activeOccurrence },
    }));
    const delayedOccurrence = sent[0];
    await act(async () => delayedA.resolve(Response.json({ ok: true, no_op: delayedOccurrence !== activeOccurrence })));
    expect(await screen.findByText('Stop did not cancel a turn')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /^Stop$/ }));
    expect(sent).toEqual(['88:2', '89:1']);
  });

  it('does not send a legacy Stop when the phase has no occurrence', async () => {
    renderPage(makeConversation({ state: { type: 'llm_requesting', attempt: 1 } }));
    expect(await screen.findByRole('button', { name: /^Stop$/ })).toBeDisabled();
    expect(api.cancelConversation).not.toHaveBeenCalled();
  });
});

describe('ConversationPage message viewer layout', () => {
  it('keeps a direct fullscreen message open out of split-pane layout', async () => {
    const { container } = renderPage(
      makeConversation(),
      slug,
      '?viewer=message&presentation=fullscreen&message=1',
    );

    await screen.findByText('keep this history visible');
    expect(container.querySelector('.app-split-pane')).not.toBeInTheDocument();
  });

  it('uses split-pane layout for a pane message on wide desktop', async () => {
    const { container } = renderPage(
      makeConversation(),
      slug,
      '?viewer=message&presentation=pane&message=1',
    );

    await waitFor(() => {
      expect(container.querySelector('.app-split-pane')).toBeInTheDocument();
    });
  });
});

describe('ConversationPage explicit composer focus', () => {
  beforeEach(() => localStorage.clear());

  const resumableError = {
    type: 'error' as const,
    message: 'Background failure',
    error_kind: 'server_error' as const,
    error: { kind: 'server_error' as const, can_auto_retry: false, can_user_resume: true },
  };

  function insertDraft(text: string) {
    act(() => window.dispatchEvent(new CustomEvent('phoenix:insert-draft', { detail: { text } })));
  }

  function changePhase(store: ConversationStore, phase: NonNullable<Conversation['state']>, sequenceId: number) {
    act(() => store.dispatch(slug, {
      type: 'sse_state_change',
      sequenceId,
      phase,
      stateUpdatedAt: Date.now() + sequenceId,
    }));
  }

  it.each([false, true])('hands wide fullscreen Send Notes back to the composer, respecting a newer modal (interrupted: %s)', async (interrupted) => {
    const { container, store } = renderPage(makeConversation(), slug, '?viewer=message&presentation=fullscreen&message=1');
    await screen.findByRole('textbox');
    // MessageViewer is lazy-loaded after route readiness mounts the composer.
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(await screen.findByRole('dialog', { name: 'Message viewer: User message #1' })).toBeInTheDocument();
    fireEvent.click(await screen.findByRole('button', { name: 'Add note to line 1' }));
    fireEvent.change(screen.getByPlaceholderText('Add your note… (Cmd/Ctrl+Enter to save)'), { target: { value: 'Please revise this passage' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add Note' }));
    fireEvent.click(screen.getByRole('button', { name: 'Send notes' }));
    const owner = screen.getByRole('button', { name: 'open owner' });
    if (interrupted) fireEvent.click(owner);
    await waitFor(() => expect(container.querySelector('.app-split-pane')).toBeInTheDocument());
    const composer = screen.getByRole('textbox');
    expect((composer as HTMLTextAreaElement).value).toContain('Please revise this passage');
    expect(screen.getByRole('button', { name: 'Close viewer' })).toBeInTheDocument();
    if (interrupted) {
      expect(owner).toHaveFocus();
      fireEvent.click(screen.getByRole('button', { name: 'close owner' }));
      expect(owner).toHaveFocus();
      fireEvent.click(screen.getByRole('button', { name: 'Close viewer' }));
    }
    await waitFor(() => expect(screen.getByRole('textbox')).toHaveFocus());
    owner.focus();
    changePhase(store, resumableError, 1);
    expect(owner).toHaveFocus();
  });

  it.each([false, true])('preserves reading focus across an error branch remount (previous insertion: %s)', async (insert) => {
    const { store } = renderPage(makeConversation());
    const original = await screen.findByRole('textbox');
    await waitFor(() => expect(original).toHaveFocus());
    if (insert) {
      original.blur();
      expect(original).not.toHaveFocus();
      insertDraft('explicit draft');
      expect(original).toHaveValue('explicit draft');
      expect(original).toHaveFocus();
    }
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();
    try {
      changePhase(store, resumableError, 1);
      const replacement = screen.getByRole('textbox');
      expect(replacement).not.toBe(original);
      expect(replacement).toHaveValue(insert ? 'explicit draft' : '');
      expect(anchor).toHaveFocus();
      changePhase(store, { type: 'idle' }, 2);
      expect(screen.getByRole('textbox')).not.toBe(replacement);
      expect(anchor).toHaveFocus();
    } finally {
      anchor.remove();
    }
  });

  it('does not replay consumed insertion focus on a same-branch update', async () => {
    const { store } = renderPage(makeConversation());
    const original = await screen.findByRole('textbox');
    await waitFor(() => expect(original).toHaveFocus());
    insertDraft('explicit draft');
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();
    try {
      changePhase(store, { type: 'llm_requesting', attempt: 1 }, 1);
      expect(screen.getByRole('textbox')).toBe(original);
      expect(anchor).toHaveFocus();
    } finally {
      anchor.remove();
    }
  });

  it.each([false, true])('preserves an intervening owner until release, then consumes pending intent once (remount: %s)', async (remount) => {
    const { store } = renderPage(makeConversation());
    const original = await screen.findByRole('textbox');
    await waitFor(() => expect(original).toHaveFocus());
    changePhase(store, { type: 'awaiting_llm' }, 1);
    insertDraft('pending draft');
    const owner = screen.getByRole('button', { name: 'open owner' });
    fireEvent.click(owner);
    changePhase(store, remount ? resumableError : { type: 'idle' }, 2);
    expect(screen.getByRole('textbox') === original).toBe(!remount);
    expect(screen.getByRole('textbox')).toHaveValue('pending draft');
    expect(owner).toHaveFocus();
    fireEvent.click(screen.getByRole('button', { name: 'close owner' }));
    expect(screen.getByRole('textbox')).toHaveFocus();
    fireEvent.click(owner);
    fireEvent.click(screen.getByRole('button', { name: 'close owner' }));
    expect(owner).toHaveFocus();
    changePhase(store, remount ? { type: 'idle' } : resumableError, 3);
    expect(owner).toHaveFocus();
  });

  it('defers pending intent to an intervening route-owned viewer', async () => {
    const { store } = renderPage(makeConversation());
    const textbox = await screen.findByRole('textbox');
    await waitFor(() => expect(textbox).toHaveFocus());
    changePhase(store, { type: 'awaiting_llm' }, 1);
    insertDraft('pending draft');
    act(() => window.dispatchEvent(new CustomEvent(OPEN_MESSAGE_VIEWER_EVENT, {
      detail: { sequenceId: 1, presentation: 'pane' },
    })));
    const close = await screen.findByRole('button', { name: 'Close viewer' });
    close.focus();
    changePhase(store, { type: 'idle' }, 2);
    expect(close).toHaveFocus();
    fireEvent.click(close);
    await waitFor(() => expect(screen.getByRole('textbox')).toHaveFocus());
    const anchor = screen.getByRole('button', { name: 'open owner' });
    anchor.focus();
    changePhase(store, resumableError, 3);
    expect(anchor).toHaveFocus();
  });

  it('does not let an older acknowledgement clear a newer unavailable request', async () => {
    const { store } = renderPage(makeConversation());
    const textbox = await screen.findByRole('textbox');
    await waitFor(() => expect(textbox).toHaveFocus());
    textbox.blur();
    textbox.addEventListener('focus', () => {
      changePhase(store, { type: 'awaiting_llm' }, 1);
      insertDraft('newer request');
    }, { once: true });
    insertDraft('older request');
    const anchor = screen.getByRole('button', { name: 'open owner' });
    anchor.focus();
    expect(textbox).toHaveValue('older request\n\nnewer request');
    changePhase(store, { type: 'idle' }, 2);
    expect(textbox).toHaveFocus();
    anchor.focus();
    changePhase(store, resumableError, 3);
    expect(anchor).toHaveFocus();
  });

  it('retains a new insertion request made while the composer is absent', async () => {
    const { store } = renderPage(makeConversation());
    const original = await screen.findByRole('textbox');
    await waitFor(() => expect(original).toHaveFocus());
    insertDraft('first draft');
    changePhase(store, { type: 'awaiting_continuation', attempt: 1 }, 1);
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();
    try {
      insertDraft('new pending draft');
      expect(anchor).toHaveFocus();
      changePhase(store, { type: 'idle' }, 2);
      const replacement = screen.getByRole('textbox');
      expect(replacement).toHaveValue('first draft\n\nnew pending draft');
      expect(replacement).toHaveFocus();
      anchor.focus();
      changePhase(store, resumableError, 3);
      expect(anchor).toHaveFocus();
    } finally {
      anchor.remove();
    }
  });
});

describe('ConversationPage route focus', () => {
  it('focuses the composer when a live conversation route becomes ready', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    renderPage(makeConversation());

    const textbox = await screen.findByRole('textbox');
    await waitFor(() => expect(textbox).toHaveFocus());
    document.body.removeChild(anchor);
  });

  it('does not steal focus when the route renders no composer', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    renderPage(makeConversation({
      state: { type: 'awaiting_user_response', questions: [] },
    }));

    await screen.findByTestId('message-history');
    expect(anchor).toHaveFocus();
    document.body.removeChild(anchor);
  });

  it('does not turn a mobile navigation into a focus request after resizing to desktop', async () => {
    viewportFlags.isDesktop = false;
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    const view = renderPage(makeConversation());
    await screen.findByRole('textbox');
    expect(anchor).toHaveFocus();

    viewportFlags.isDesktop = true;
    view.rerenderPage();
    expect(anchor).toHaveFocus();
    document.body.removeChild(anchor);
  });

  it('does not focus a composer underneath a route-owned modal viewer', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    renderPage(makeConversation(), slug, '?viewer=message&presentation=fullscreen&message=1');

    await screen.findByTestId('message-history');
    expect(anchor).toHaveFocus();
    document.body.removeChild(anchor);
  });

  it('focuses the composer when an already-active browser session intentionally keeps its viewer closed', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    renderPage(makeConversation({ browser_session_active: true }));

    const textbox = await screen.findByRole('textbox');
    await waitFor(() => expect(textbox).toHaveFocus());
    document.body.removeChild(anchor);
  });

  it('preserves reading focus for a message deep link', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    renderPage(makeConversation(), slug, '#message-m1');

    await screen.findByTestId('message-history');
    expect(anchor).toHaveFocus();
    document.body.removeChild(anchor);
  });

  it('preserves the topmost focus scope during conversation entry', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    renderPage(makeConversation(), slug, '', '/c', true);

    await screen.findByRole('textbox');
    expect(anchor).toHaveFocus();
    document.body.removeChild(anchor);
  });

  it('defers the navigation focus request until a temporary disabled composer becomes writable', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    const { store } = renderPage(makeConversation({ state: { type: 'awaiting_continuation', attempt: 1 } }));
    await waitFor(() => expect(screen.getAllByRole('status').some((region) => region.textContent)).toBe(true));
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(anchor).toHaveFocus();

    act(() => {
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 1,
        phase: { type: 'idle' },
        stateUpdatedAt: Date.now() + 1,
      });
    });

    const textbox = await screen.findByRole('textbox');
    expect(textbox).toBeEnabled();
    expect(textbox).toHaveFocus();
    document.body.removeChild(anchor);
  });

  it('keeps focus pending while awaiting the LLM, then focuses when chat becomes writable', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    const { store } = renderPage(makeConversation({ state: { type: 'awaiting_llm' } }));
    const textbox = await screen.findByRole('textbox');
    expect(anchor).toHaveFocus();

    act(() => {
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 1,
        phase: { type: 'llm_requesting', attempt: 1 },
        stateUpdatedAt: Date.now() + 1,
      });
    });

    await waitFor(() => expect(textbox).toHaveFocus());
    document.body.removeChild(anchor);
  });

  it('preserves continuation-recovery action ownership', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    renderPage(makeConversation({
      state: {
        type: 'recoverable_continuation_failure',
        message: 'Summary failed',
        error_kind: 'server_error',
        operation_id: 'op-1',
        attempt: 1,
      },
    }));

    await screen.findByRole('button', { name: /retry summary/i });
    expect(anchor).toHaveFocus();
    document.body.removeChild(anchor);
  });

  it('retains focus intent while provisioning, then focuses when the same route becomes writable', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    const { store } = renderPage(makeConversation({ state: { type: 'provisioning' } }));
    await screen.findByText(/Creating conversation/);
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(anchor).toHaveFocus();

    act(() => {
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 1,
        phase: { type: 'llm_requesting', attempt: 1 },
        stateUpdatedAt: Date.now() + 1,
      });
    });

    const textbox = await screen.findByRole('textbox');
    await waitFor(() => expect(textbox).toHaveFocus());
    document.body.removeChild(anchor);
  });
});

describe('ConversationPage message delivery reconciliation', () => {
  it('retires local steering ownership before a cross-client cancellation can re-expose it', async () => {
    const messageId = 'queued-then-cancelled';
    localStorage.setItem(`phoenix:queue:${conversationId}`, JSON.stringify([{
      localId: messageId,
      conversationId,
      text: 'must stay cancelled',
      timestamp: 1,
      status: 'steering_queued',
      acceptedAfterEventSeq: 0,
    }]));
    const { store } = renderPage(makeConversation({
      state: { type: 'llm_requesting', attempt: 1 },
    }));
    await screen.findByText('keep this history visible');

    const connection = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
    act(() => {
      connection.onValidatedSteeringQueued?.(messageId);
      store.dispatch(slug, {
        type: 'sse_steer_message_queued',
        sequenceId: 1,
        message: { message_id: messageId, origin: { kind: 'user_api' }, text: 'must stay cancelled', images: [], files: [] },
      });
      store.dispatch(slug, {
        type: 'sse_steer_message_cancelled',
        sequenceId: 2,
        messageId,
      });
    });

    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(`phoenix:queue:${conversationId}`) ?? '[]')).toEqual([]);
    });
    expect(screen.queryByText('must stay cancelled')).not.toBeInTheDocument();
    expect(store.getSnapshot(slug).steeringMessages).toEqual([]);
  });

  it('does not overwrite authoritative idle when SSE completes before the chat POST response', async () => {
    const response = deferred<{ queued: boolean; steering: boolean }>();
    const sendMessage = vi.spyOn(api, 'sendMessage').mockReturnValue(response.promise);
    const { store } = renderPage(makeConversation());

    const textbox = await screen.findByRole('textbox');
    fireEvent.change(textbox, { target: { value: 'race this request' } });
    fireEvent.click(screen.getByRole('button', { name: /send/i }));
    await waitFor(() => expect(sendMessage).toHaveBeenCalledTimes(1));

    act(() => {
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 1,
        phase: { type: 'llm_requesting', attempt: 1 },
        stateUpdatedAt: Date.now() + 10,
      });
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 2,
        phase: { type: 'idle' },
        stateUpdatedAt: Date.now() + 11,
      });
    });
    expect(store.getSnapshot(slug).phase.type).toBe('idle');

    await act(async () => {
      response.resolve({ queued: true, steering: false });
      await response.promise;
    });

    await waitFor(() => expect(store.getSnapshot(slug).phase.type).toBe('idle'));
  });

  it('rolls back an optimistic phase when expansion rejects before a turn starts', async () => {
    vi.spyOn(api, 'sendMessage').mockRejectedValue(new ExpansionError({
      error: 'No matching reference',
      error_type: 'skill_invocation_failed',
      reference: '/broken-skill',
    }));
    const { store } = renderPage(makeConversation());

    const textbox = await screen.findByRole('textbox');
    fireEvent.change(textbox, { target: { value: '/broken-skill' } });
    fireEvent.click(screen.getByRole('button', { name: /send/i }));

    await waitFor(() => expect(store.getSnapshot(slug).phase.type).toBe('idle'));
  });

  it('keeps the composer usable after a prompt rejection while the accepted recovery awaits SSE', async () => {
    const response = deferred<{ queued: boolean; steering: boolean }>();
    vi.spyOn(api, 'sendMessage').mockReturnValue(response.promise);
    const errorState = {
      type: 'error' as const,
      message: 'invalid_prompt: rejected',
      error_kind: 'prompt_rejected' as const,
      error: {
        kind: 'prompt_rejected' as const,
        can_auto_retry: false,
        can_user_resume: true,
      },
    };
    const { store } = renderPage(makeConversation({ state: errorState }));
    await waitFor(() => expect(hooksMockState.useConnection).toHaveBeenCalled());
    const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
    act(() => options.dispatch({
      type: 'sse_init',
      payload: makeConnectionInit(makeConversation({ state: errorState })),
    }));

    const textbox = await screen.findByRole('textbox');
    fireEvent.change(textbox, { target: { value: 'retry from error' } });
    const form = textbox.closest('form');
    const sendButton = form?.querySelector<HTMLButtonElement>('button[type="submit"]');
    expect(sendButton).not.toBeNull();
    fireEvent.click(sendButton!);

    await waitFor(() => expect(store.getSnapshot(slug).phase.type).toBe('awaiting_llm'));
    response.resolve({ queued: true, steering: false });
    await response.promise;
    expect(store.getSnapshot(slug).phase.type).toBe('awaiting_llm');
  });

  it.each(['prompt_rejected', 'invalid_request'] as const)('sends %s recovery as a new continue message', async (kind) => {
    const sendMessage = vi.spyOn(api, 'sendMessage').mockResolvedValue({
      queued: true,
      steering: false,
    });
    const errorState = {
      type: 'error' as const,
      message: 'Provider rejected the request',
      error_kind: kind,
      error: {
        kind,
        can_auto_retry: false,
        can_user_resume: true,
      },
    };
    renderPage(makeConversation({ state: errorState }));

    fireEvent.click(await screen.findByRole('button', { name: /retry.*continue/i }));
    await waitFor(() => expect(sendMessage).toHaveBeenCalledTimes(1));
    expect(sendMessage.mock.calls[0]?.[1]).toBe('continue');
  });

  it.each([
    [{ type: 'completed' }, null],
    [{ type: 'failed', message: 'could not finish' }, 'could not finish'],
  ] as const)('shows a finished sub-agent without an error about its state (%o)', async (state, reason) => {
    renderPage(makeConversation({ state, parent_conversation_id: 'parent' }));
    await screen.findByText('keep this history visible');
    expect(screen.queryByText('Unable to read conversation state')).toBeNull();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(screen.queryByTestId('terminal-panel')).toBeNull();
    if (reason) expect(screen.getByText('Sub-agent failed').parentElement).toHaveTextContent(reason);
    else expect(screen.queryByText('Sub-agent failed')).toBeNull();
  });

  it('shows unreadable state without provider recovery actions or composer', async () => {
    renderPage(makeConversation({ state: { type: 'client_decode_error', message: 'Unknown state' } }));

    await screen.findByText('Unable to read conversation state');
    expect(screen.getByText('Reload Phoenix to retrieve the conversation state.')).toBeInTheDocument();
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /retry.*continue/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /dismiss/i })).not.toBeInTheDocument();
    expect(screen.queryByText(/start a new conversation/i)).not.toBeInTheDocument();
  });

  it('does not expose a composer for a terminal content-filter error', async () => {
    const errorState = {
      type: 'error' as const,
      message: 'content filtered',
      error_kind: 'content_filter' as const,
      error: {
        kind: 'content_filter' as const,
        can_auto_retry: false,
        can_user_resume: false,
      },
    };
    renderPage(makeConversation({ state: errorState }));

    await screen.findByText(/start a new conversation/i);
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
  });

  it('rolls back an optimistic phase after a steering response despite non-phase SSE traffic', async () => {
    const response = deferred<{ queued: boolean; steering: boolean }>();
    vi.spyOn(api, 'sendMessage').mockReturnValue(response.promise);
    const { store } = renderPage(makeConversation());

    const textbox = await screen.findByRole('textbox');
    fireEvent.change(textbox, { target: { value: 'becomes steering' } });
    fireEvent.click(screen.getByRole('button', { name: /send/i }));
    await waitFor(() => expect(store.getSnapshot(slug).phase.type).toBe('awaiting_llm'));

    act(() => {
      store.dispatch(slug, { type: 'sse_sequence_consumed', sequenceId: 1 });
    });
    await act(async () => {
      response.resolve({ queued: true, steering: true });
      await response.promise;
    });

    await waitFor(() => expect(store.getSnapshot(slug).phase.type).toBe('idle'));
  });

  it('rolls back an optimistic phase after a failed POST despite non-phase SSE traffic', async () => {
    const response = deferred<{ queued: boolean; steering: boolean }>();
    vi.spyOn(api, 'sendMessage').mockReturnValue(response.promise);
    const { store } = renderPage(makeConversation());

    const textbox = await screen.findByRole('textbox');
    fireEvent.change(textbox, { target: { value: 'failed request' } });
    fireEvent.click(screen.getByRole('button', { name: /send/i }));
    await waitFor(() => expect(store.getSnapshot(slug).phase.type).toBe('awaiting_llm'));

    act(() => {
      store.dispatch(slug, { type: 'sse_sequence_consumed', sequenceId: 1 });
    });
    await act(async () => {
      response.reject(new Error('network failed'));
      await response.promise.catch(() => undefined);
    });

    await waitFor(() => expect(store.getSnapshot(slug).phase.type).toBe('idle'));
  });

  it('rolls back and reconciles an idempotent direct replay without waiting for SSE', async () => {
    const sendMessage = vi.spyOn(api, 'sendMessage').mockResolvedValue({
      queued: true,
      steering: false,
      already_persisted: true,
    });
    vi.mocked(api.reconcileAcceptedMessages).mockResolvedValue({
      conversation_idle: true,
      entries: [{
        message_id: 'idempotent-replay',
        status: 'persisted',
        message: { ...historyMessage, message_id: 'idempotent-replay', sequence_id: 20 },
      }],
    });
    localStorage.setItem(`phoenix:queue:${conversationId}`, JSON.stringify([{
      localId: 'idempotent-replay',
      conversationId,
      text: 'already persisted',
      timestamp: 1,
      status: 'pending',
    }]));
    const { store } = renderPage(makeConversation());

    await waitFor(() => expect(sendMessage).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(store.getSnapshot(slug).phase.type).toBe('idle'));
    await waitFor(() => expect(api.reconcileAcceptedMessages).toHaveBeenCalled());
    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(`phoenix:queue:${conversationId}`) ?? '[]')).toEqual([]);
    });
  });

  it('keeps a fresh direct message retryable while its SSE echo is missing', async () => {
    const sendMessage = vi.spyOn(api, 'sendMessage').mockResolvedValue({
      queued: true,
      steering: false,
    });
    renderPage(makeConversation());

    const textbox = await screen.findByRole('textbox');
    fireEvent.change(textbox, { target: { value: 'accepted without echo' } });
    fireEvent.click(screen.getByRole('button', { name: /send/i }));

    await waitFor(() => expect(sendMessage).toHaveBeenCalledTimes(1));
    await waitFor(() => {
      const queue = JSON.parse(
        localStorage.getItem(`phoenix:queue:${conversationId}`) ?? '[]',
      ) as Array<{ status: string }>;
      expect(queue[0]?.status).toBe('pending');
    });
    expect(sendMessage).toHaveBeenCalledTimes(1);
  });

  it('prevents overlapping composer submissions while the first POST is unresolved', async () => {
    const response = deferred<{ queued: boolean; steering: boolean }>();
    const sendMessage = vi.spyOn(api, 'sendMessage').mockReturnValue(response.promise);
    renderPage(makeConversation());

    const textbox = await screen.findByRole('textbox');
    const sendButton = screen.getByRole('button', { name: /send/i });
    fireEvent.change(textbox, { target: { value: 'first submission' } });
    fireEvent.click(sendButton);
    fireEvent.change(textbox, { target: { value: 'overlapping submission' } });
    fireEvent.click(sendButton);

    await waitFor(() => expect(sendMessage).toHaveBeenCalledTimes(1));
    expect(
      JSON.parse(localStorage.getItem(`phoenix:queue:${conversationId}`) ?? '[]'),
    ).toHaveLength(1);
    response.resolve({ queued: true, steering: false });
    await response.promise;
  });

  it('reconciles accepted messages from a non-working error phase', async () => {
    const acceptedId = 'accepted-error';
    localStorage.setItem(`phoenix:queue:${conversationId}`, JSON.stringify([{
      localId: acceptedId,
      conversationId,
      text: 'accepted before error',
      timestamp: 1,
      status: 'accepted',
      acceptedAfterEventSeq: 0,
    }]));
    vi.mocked(api.reconcileAcceptedMessages).mockResolvedValue({
      conversation_idle: true,
      entries: [{
        message_id: acceptedId,
        status: 'persisted',
        message: { ...historyMessage, message_id: acceptedId, sequence_id: 20 },
      }],
    });
    const { store } = renderPage(makeConversation({
      state: { type: 'error', message: 'retryable', error_kind: 'server_error' },
    }));

    await waitFor(() => expect(api.reconcileAcceptedMessages).toHaveBeenCalled());
    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(`phoenix:queue:${conversationId}`) ?? '[]')).toEqual([]);
    });
    expect(store.getSnapshot(slug).messages.map((message) => message.message_id)).toContain(acceptedId);
  });

  it('exact-ID reconciles an accepted direct message after its SSE echo is missed', async () => {
    const acceptedId = 'accepted-direct';
    localStorage.setItem(`phoenix:queue:${conversationId}`, JSON.stringify([{
      localId: acceptedId,
      conversationId,
      text: 'accepted direct',
      timestamp: 1,
      status: 'accepted',
      acceptedAfterEventSeq: 0,
    }]));
    vi.mocked(api.reconcileAcceptedMessages).mockResolvedValue({
      conversation_idle: true,
      entries: [{
        message_id: acceptedId,
        status: 'persisted',
        message: { ...historyMessage, message_id: acceptedId, sequence_id: 20 },
      }],
    });
    const { store } = renderPage(makeConversation({
      state: { type: 'llm_requesting', attempt: 1 },
    }));

    await screen.findByText('keep this history visible');
    act(() => {
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 1,
        phase: { type: 'idle' },
        stateUpdatedAt: Date.now() + 5,
      });
    });

    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(`phoenix:queue:${conversationId}`) ?? '[]')).toEqual([]);
    });
    expect(store.getSnapshot(slug).messages.map((message) => message.message_id)).toContain(acceptedId);
  });

  it('chunks more than 100 accepted entries within the reconciliation API limit', async () => {
    const acceptedIds = Array.from({ length: 205 }, (_, index) => `accepted-${index}`);
    localStorage.setItem(`phoenix:queue:${conversationId}`, JSON.stringify(acceptedIds.map((localId) => ({
      localId,
      conversationId,
      text: localId,
      timestamp: 1,
      status: 'steering_queued',
      acceptedAfterEventSeq: 0,
    }))));
    vi.mocked(api.reconcileAcceptedMessages).mockImplementation(async (_conversationId, ids) => ({
      conversation_idle: true,
      entries: ids.map((messageId, index) => ({
        message_id: messageId,
        status: 'persisted' as const,
        message: { ...historyMessage, message_id: messageId, sequence_id: index + 20 },
      })),
    }));
    const { store } = renderPage(makeConversation({
      state: { type: 'llm_requesting', attempt: 1 },
    }));

    await screen.findByText('keep this history visible');
    act(() => {
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 1,
        phase: { type: 'idle' },
        stateUpdatedAt: Date.now() + 5,
      });
    });

    await waitFor(() => expect(api.reconcileAcceptedMessages).toHaveBeenCalledTimes(3));
    expect(vi.mocked(api.reconcileAcceptedMessages).mock.calls.map((call) => call[1].length)).toEqual([
      100, 100, 5,
    ]);
  });

  it('retries idle reconciliation when connectivity returns after a transient failure', async () => {
    const acceptedId = 'accepted-reconnect';
    localStorage.setItem(`phoenix:queue:${conversationId}`, JSON.stringify([{
      localId: acceptedId,
      conversationId,
      text: 'queued reconnect',
      timestamp: 1,
      status: 'steering_queued',
      acceptedAfterEventSeq: 0,
    }]));
    const firstAttempt = deferred<Awaited<ReturnType<typeof api.reconcileAcceptedMessages>>>();
    vi.mocked(api.reconcileAcceptedMessages)
      .mockImplementationOnce(() => firstAttempt.promise)
      .mockResolvedValueOnce({
        conversation_idle: true,
        entries: [{
          message_id: acceptedId,
          status: 'persisted',
          message: { ...historyMessage, message_id: acceptedId, sequence_id: 20 },
        }],
      });
    hooksMockState.useConnection.mockReturnValue({
      state: 'connected', attempt: 0, nextRetryIn: null, retryNow: vi.fn(),
    });
    const { store, rerenderPage } = renderPage(makeConversation({
      state: { type: 'llm_requesting', attempt: 1 },
    }));

    await screen.findByText('keep this history visible');
    act(() => {
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 1,
        phase: { type: 'idle' },
        stateUpdatedAt: Date.now() + 5,
      });
    });
    await waitFor(() => expect(api.reconcileAcceptedMessages).toHaveBeenCalledTimes(1));
    await act(async () => {
      firstAttempt.reject(new Error('offline'));
      await firstAttempt.promise.catch(() => {});
    });

    hooksMockState.useConnection.mockReturnValue({
      state: 'offline', attempt: 1, nextRetryIn: null, retryNow: vi.fn(),
    });
    rerenderPage();
    hooksMockState.useConnection.mockReturnValue({
      state: 'reconnected', attempt: 0, nextRetryIn: null, retryNow: vi.fn(),
    });
    rerenderPage();

    await waitFor(() => expect(api.reconcileAcceptedMessages).toHaveBeenCalledTimes(2));
    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(`phoenix:queue:${conversationId}`) ?? '[]')).toEqual([]);
    });
  });

  it('compacts accepted steering entries after newer authoritative idle history contains their IDs', async () => {
    const acceptedIds = ['accepted-1', 'accepted-2'];
    localStorage.setItem(`phoenix:queue:${conversationId}`, JSON.stringify(acceptedIds.map((localId) => ({
      localId,
      conversationId,
      text: `queued ${localId}`,
      timestamp: 1,
      status: 'steering_queued',
      acceptedAfterEventSeq: 0,
    }))));
    vi.mocked(api.reconcileAcceptedMessages).mockResolvedValue({
      conversation_idle: true,
      entries: acceptedIds.map((messageId, index) => ({
        message_id: messageId,
        status: 'persisted',
        message: {
          ...historyMessage,
          message_id: messageId,
          sequence_id: index + 20,
        },
      })),
    });
    const sendMessage = vi.spyOn(api, 'sendMessage');
    const { store } = renderPage(makeConversation({
      state: { type: 'llm_requesting', attempt: 1 },
    }));

    await screen.findByText('keep this history visible');
    act(() => {
      store.dispatch(slug, {
        type: 'sse_state_change',
        sequenceId: 1,
        phase: { type: 'idle' },
        stateUpdatedAt: Date.now() + 5,
      });
    });

    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(`phoenix:queue:${conversationId}`) ?? '[]')).toEqual([]);
    });
    expect(sendMessage).not.toHaveBeenCalled();
    expect(store.getSnapshot(slug).messages.map((message) => message.message_id)).toEqual(
      expect.arrayContaining(acceptedIds),
    );
  });
});

describe('owned conversation navigation', () => {
  it('drops a successful slug resolution after the initiating conversation changes', async () => {
    let resolveSlug!: (slug: string) => void;
    vi.mocked(api.getConversationSlug).mockReturnValue(new Promise((resolve) => { resolveSlug = resolve; }));
    let ownerGeneration = 1;

    const pending = resolveOwnedConversationTarget(
      'successor-id',
      ownerGeneration,
      () => ownerGeneration,
      'Failed to open work conversation',
    );
    ownerGeneration += 1;
    resolveSlug('successor-slug');

    await expect(pending).resolves.toEqual({ kind: 'stale' });
  });

  it('drops a failed slug resolution after the initiating conversation changes', async () => {
    let rejectSlug!: (error: Error) => void;
    vi.mocked(api.getConversationSlug).mockReturnValue(new Promise((_resolve, reject) => { rejectSlug = reject; }));
    let ownerGeneration = 1;

    const pending = resolveOwnedConversationTarget(
      'fork-id',
      ownerGeneration,
      () => ownerGeneration,
      'Created fork conversation.',
    );
    ownerGeneration += 1;
    rejectSlug(new Error('network unavailable'));

    await expect(pending).resolves.toEqual({ kind: 'stale' });
  });

  it('drops a resolution after an owner leaves and returns to the same route identity', async () => {
    let resolveSlug!: (slug: string) => void;
    vi.mocked(api.getConversationSlug).mockReturnValue(new Promise((resolve) => { resolveSlug = resolve; }));
    let ownerGeneration = 1;

    const pending = resolveOwnedConversationTarget(
      'successor-id',
      ownerGeneration,
      () => ownerGeneration,
      'Failed to open work conversation',
    );
    ownerGeneration += 2;
    resolveSlug('successor-slug');

    await expect(pending).resolves.toEqual({ kind: 'stale' });
  });

  it('returns a target only while the initiating conversation still owns navigation', async () => {
    vi.mocked(api.getConversationSlug).mockResolvedValue('successor-slug');

    await expect(resolveOwnedConversationTarget(
      'successor-id',
      1,
      () => 1,
      'Failed to open work conversation',
    )).resolves.toEqual({ kind: 'found', slug: 'successor-slug' });
  });
});

// Handoff controls are gated on `isArchived`, which stays true until
// archive status is confirmed asynchronously. A findBy* query resolves on
// existence rather than enabled-ness, so a click issued the moment the
// control appears can land while it is still inert and be dropped.
async function clickWhenEnabled(control: HTMLElement) {
  await waitFor(() => expect(control).toBeEnabled());
  await act(async () => {
    fireEvent.click(control);
  });
}

describe('ConversationPage context exhausted handoff', () => {
  it('continues generated text using its actual persisted continuation message identity', async () => {
    vi.mocked(api.continueConversation).mockResolvedValue({ status: 'dispatch_failed', conversation_id: 'successor', error: 'Retain parent' });
    renderPage(makeConversation({ state: { type: 'context_exhausted', summary: 'Generated summary' } }), slug, '', '/c', false, [
      { ...historyMessage, message_id: 'persisted-continuation-row', message_type: 'continuation', content: { summary: 'Generated summary' } },
    ]);
    await clickWhenEnabled(await screen.findByRole('button', { name: 'Continue' }));
    await waitFor(() => expect(api.continueConversation).toHaveBeenCalledWith(conversationId, expect.objectContaining({ handoff: 'Generated summary', source: { kind: 'summary', message_id: 'persisted-continuation-row' } })));
  });

  it('offers reviewed input and model guidance rather than unchanged retry on deterministic capacity failure', async () => {
    renderPage(makeConversation({ state: { type: 'recoverable_continuation_failure', message: 'Protected input exceeds successor target', error_kind: 'context_capacity_conflict', operation_id: 'op', attempt: 1 } }));
    expect(await screen.findByRole('region', { name: 'Continuation handoff recovery' })).toBeInTheDocument();
    expect(screen.getByText('Protected input exceeds successor target')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Retry summary' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Regenerate handoff' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Check fit' })).toBeInTheDocument();
    expect(screen.getByText(/conversation model selector/)).toBeInTheDocument();
  });

  it('keeps continuation recovery read-only while aggregate mutations are disabled', async () => {
    renderPage(makeConversation({ state: { type: 'recoverable_continuation_failure', message: 'Network interrupted', error_kind: 'network', operation_id: 'op', attempt: 1 } }), slug, '', '/c', false, [historyMessage], false);
    const retry = await screen.findByRole('button', { name: 'Retry summary' });
    expect(retry).toBeDisabled();
    fireEvent.click(retry);
    expect(api.triggerContinuation).not.toHaveBeenCalled();
    expect(api.continueConversation).not.toHaveBeenCalled();
  });

  it('keeps reviewed handoff controls disabled while aggregate mutations are disabled', async () => {
    renderPage(makeConversation({ state: { type: 'context_exhausted', summary: 'Generated summary' } }), slug, '', '/c', false, [historyMessage], false);
    const regenerate = await screen.findByRole('button', { name: 'Regenerate handoff' });
    expect(regenerate).toBeDisabled();
    fireEvent.click(regenerate);
    expect(api.triggerContinuation).not.toHaveBeenCalled();
    expect(api.continueConversation).not.toHaveBeenCalled();
  });

  it('keeps explicit retry for a transient continuation failure', async () => {
    renderPage(makeConversation({ state: { type: 'recoverable_continuation_failure', message: 'Network interrupted', error_kind: 'network', operation_id: 'op', attempt: 1 } }));
    const retry = await screen.findByRole('button', { name: 'Retry summary' });
    await clickWhenEnabled(retry);
    expect(api.triggerContinuation).toHaveBeenCalledWith(conversationId);
  });

  it('offers regeneration for an old exhausted notice without matching its text', async () => {
    renderPage(makeConversation({ state: { type: 'context_exhausted', summary: 'Old generic notice' } }));
    await clickWhenEnabled(await screen.findByRole('button', { name: 'Regenerate handoff' }));
    expect(api.triggerContinuation).toHaveBeenCalledWith(conversationId);
  });

  it('dispatch_failed keeps the edit on the parent for durable retry', async () => {
    vi.mocked(api.continueConversation).mockResolvedValue({
      status: 'dispatch_failed',
      conversation_id: 'successor-1',
      slug: 'successor-1',
      error: 'Dispatch failed upstream',
    } as never);

    renderPage(makeConversation({
      state: { type: 'context_exhausted', summary: 'Generated summary' },
      conv_mode_label: 'Work',
    }));

    await clickWhenEnabled(await screen.findByRole('button', { name: 'Edit first' }));
    const handoff = await screen.findByTestId('context-exhausted-handoff');
    fireEvent.change(handoff, { target: { value: 'Edited handoff for successor' } });
    fireEvent.click(screen.getByRole('button', { name: 'Continue with edits' }));

    await waitFor(() => expect(api.continueConversation).toHaveBeenCalledWith(
      conversationId,
      expect.objectContaining({ handoff: 'Edited handoff for successor', message_id: expect.any(String) }),
    ));
    expect(await screen.findByText('Dispatch failed upstream')).toBeInTheDocument();
    expect(screen.getByTestId('context-exhausted-handoff')).toHaveValue('Edited handoff for successor');
    expect(localStorage.getItem('seed-draft:successor-1')).toBeNull();
  });

  it.skip('keeps an existing continuation retry failure on the parent', async () => {
    vi.mocked(api.continueConversation).mockResolvedValue({
      status: 'dispatch_failed',
      conversation_id: 'successor-pending',
      error: 'Still unavailable',
    } as never);

    renderPage(makeConversation({
      state: { type: 'context_exhausted', summary: 'Generated summary' },
      conv_mode_label: 'Work',
      continued_in_conv_id: 'successor-pending',
    }));

    const continuation = await screen.findByTestId('continuation-link');
    await clickWhenEnabled(continuation);
    expect(await screen.findByText('Still unavailable')).toBeInTheDocument();
    expect(screen.getByTestId('continuation-link')).toBeInTheDocument();
  });

  it.skip('opens the existing continuation instead of re-seeding the generated summary', async () => {
    vi.mocked(api.continueConversation).mockResolvedValue({
      status: 'already_exists',
      conversation_id: 'successor-2',
      slug: 'successor-2',
    } as never);

    renderPage(makeConversation({
      state: { type: 'context_exhausted', summary: 'Generated summary' },
      conv_mode_label: 'Work',
      continued_in_conv_id: 'successor-2',
    }));

    expect(await screen.findByText('Generated summary')).toBeInTheDocument();
    expect(screen.queryByTestId('context-exhausted-handoff')).not.toBeInTheDocument();
    await act(async () => fireEvent.click(screen.getByTestId('continuation-link')));

    await waitFor(() => expect(api.continueConversation).toHaveBeenCalledWith(
      conversationId,
      expect.objectContaining({ handoff: 'Generated summary', message_id: expect.any(String) }),
    ));
    expect(localStorage.getItem('seed-draft:successor-2')).toBeNull();
  });
});

describe('ConversationPage continued handoff before its exact state arrives', () => {
  const full = { type: 'context_exhausted', summary: 'Generated summary' } as const;
  const listed = { type: 'context_exhausted' } as const;
  const continued = (state: NonNullable<Conversation['state']>, updatedAt = '2026-11-01T00:00:00Z') => makeConversation({
    state, continued_in_conv_id: 'successor-1', updated_at: updatedAt,
  });
  const load = (store: ConversationStore) => act(() => {
    const conversation = continued(full);
    store.dispatch(conversation.slug, {
      type: 'set_initial_data', conversationId: conversation.id, conversation,
      messages: [{ ...historyMessage, conversation_id: conversation.id }], phase: full,
      contextWindow: { used: 0 }, transcriptGeneration: 1,
    });
  });
  const expectNoHandoff = () => {
    expect(screen.queryByText('Generated summary')).not.toBeInTheDocument();
    expect(screen.queryByText(/No generated summary is ready/)).not.toBeInTheDocument();
    expect(screen.queryByTestId('continuation-link')).not.toBeInTheDocument();
    expect(screen.queryByTestId('context-exhausted-handoff')).not.toBeInTheDocument();
  };
  // Cmd-K and links open the page itself; history and products embed it read-only.
  const entries = [['opened from Cmd-K or a link', true], ['embedded in history', false]] as const;

  it.each(entries)('loads then shows when a listed state is all it has: %s', async (_, mutationEnabled) => {
    const { store } = renderPage(continued(listed), undefined, '', '/c', false, [historyMessage], mutationEnabled);
    expect(await screen.findByText('Loading handoff…')).toBeInTheDocument();
    expectNoHandoff();
    expect(api.continueConversation).not.toHaveBeenCalled();
    load(store);
    expect(await screen.findByText('Generated summary')).toBeInTheDocument();
    expect(screen.queryByText('Loading handoff…')).not.toBeInTheDocument();
  });

  it.each(entries)('keeps showing it when a list poll refreshes the row: %s', async (_, mutationEnabled) => {
    const { store } = renderPage(continued(full), undefined, '', '/c', false, [historyMessage], mutationEnabled);
    expect(await screen.findByText('Generated summary')).toBeInTheDocument();
    act(() => { store.upsertSnapshots([continued(listed, '2099-01-01T00:00:00Z')]); });
    expect(screen.getByText('Generated summary')).toBeInTheDocument();
    expect(screen.queryByText('Loading handoff…')).not.toBeInTheDocument();
  });

  it('does not take a transcript state from a list row', () => {
    const store = new ConversationStore();
    const row = continued(listed);
    store.upsertSnapshots([row]);
    expect(store.getSnapshot(row.slug).phase).toEqual({ type: 'idle' });
    load(store);
    store.upsertSnapshots([continued(listed, '2099-01-01T00:00:00Z')]);
    expect(store.getSnapshot(row.slug).phase).toEqual(full);
  });
});

describe('ConversationPage archived read-only rendering', () => {
  it('keeps archived error conversations free of work actions', async () => {
    renderPage(makeConversation({
      archived: true,
      conv_mode_label: 'Work',
      state: { type: 'error', message: 'Historical failure', error_kind: 'server_error' },
    }));

    expect(await screen.findByText('Historical failure')).toBeInTheDocument();
    expect(screen.queryByTestId('work-control-bar')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /clean up/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /abandon/i })).not.toBeInTheDocument();
  });

  it('shows message history but hides composer, work actions, terminal, files, and work scope for archived idle conversations', async () => {
    renderPage(makeConversation({ archived: true }));

    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /send/i })).not.toBeInTheDocument();
    expect(screen.queryByTestId('terminal-panel')).not.toBeInTheDocument();
    expect(screen.queryByTestId('work-control-bar')).not.toBeInTheDocument();
    expect(screen.queryByTestId('file-tree')).not.toBeInTheDocument();
    expect(screen.queryByText(/^Files$/)).not.toBeInTheDocument();
    expect(screen.queryByText(/Work \d+/)).not.toBeInTheDocument();
    expect(screen.getByText('MCP')).toBeInTheDocument();
    expect(screen.getByText('Skills')).toBeInTheDocument();
  });

  it('keeps composer, work actions, terminal, files, and work scope for non-archived idle conversations', async () => {
    renderPage(makeConversation());

    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    expect(await screen.findByRole('textbox')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /send/i })).toBeInTheDocument();
    expect(await screen.findByTestId('terminal-panel')).toBeInTheDocument();
    expect(screen.getByTestId('work-control-bar')).toBeInTheDocument();
    expect(screen.getByTestId('file-tree')).toHaveTextContent('/repo/.phoenix/worktrees/conv-archived');
    expect(screen.getByRole('button', { name: /Work/ })).toBeInTheDocument();
  });

  it('moves the mobile terminal out of persistent conversation chrome into a launcher sheet', async () => {
    viewportFlags.isDesktop = false;
    viewportFlags.isWideDesktop = false;
    Object.defineProperty(window, 'matchMedia', {
      configurable: true,
      value: vi.fn().mockImplementation((query: string) => ({
        matches: query === '(max-width: 1024px)',
        media: query,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      })),
    });

    renderPage(makeConversation());

    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    expect(await screen.findByRole('textbox')).toBeInTheDocument();
    const terminal = await screen.findByTestId('terminal-panel');
    expect(document.querySelector('.conversation-column')).not.toContainElement(terminal);
    expect(document.querySelector('.conversation-column')).toContainElement(document.querySelector('#state-bar'));
    expect(document.querySelector('.mobile-terminal-sheet')).toContainElement(terminal);

    expect(document.querySelector('.mobile-terminal-sheet')).not.toHaveClass('mobile-terminal-sheet--open');

    fireEvent.click(document.querySelector('.statebar-chevron')!);
    fireEvent.click(screen.getByRole('button', { name: /Open terminal/ }));
    const close = screen.getByRole('button', { name: 'Close terminal' });
    expect(close).toHaveFocus();
    fireEvent.keyDown(close, { key: 'Tab', shiftKey: true });
    expect(close).toHaveFocus();
    expect(document.querySelector('.conversation-column')).toHaveProperty('inert', true);

    fireEvent.click(close);
    expect(document.querySelector('.conversation-column')).toHaveProperty('inert', false);
    return waitFor(() => {
      expect(screen.getByRole('button', { name: /Open terminal/ })).toHaveFocus();
    });
  });

  it('uses the Ember journey name in the coordinator state bar', async () => {
    const conversation = makeConversation({ slug: 'implementation-slug' });
    renderPage(conversation, conversation.slug, '', '/global');

    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    expect(document.querySelector('.statebar-mobile-slug .slug-text')).toHaveTextContent('Ember');
  });

  it('does not expose a conversation terminal on coordinator routes', async () => {
    viewportFlags.isDesktop = false;
    viewportFlags.isWideDesktop = false;

    const conversation = makeConversation();
    renderPage(conversation, conversation.slug, '', '/global');

    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    expect(screen.queryByTestId('terminal-panel')).not.toBeInTheDocument();
    expect(document.querySelector('.mobile-terminal-sheet')).toBeNull();
  });

  it('resolves a UUID route by id before opening its stream', async () => {
    const uuidRoute = '123e4567-e89b-42d3-a456-426614174000';
    const uuidConversation = makeConversation({ id: uuidRoute, slug: 'uuid-archived', archived: true });
    vi.mocked(api.getConversationRoute).mockResolvedValue({
      id: uuidConversation.id,
      slug: uuidConversation.slug,
    });

    renderPage(uuidConversation, uuidRoute);

    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    await waitFor(() => expect(api.getConversationRoute).toHaveBeenCalledWith(uuidRoute));
    expect(api.getConversationRouteBySlug).not.toHaveBeenCalledWith(uuidRoute);
    await waitFor(() => {
      const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
      expect(options.conversationId).toBe(uuidConversation.id);
    });
  });

  it('opens the authoritative stream without accessing transcript IndexedDB stores', async () => {
    const conversation = makeConversation();

    renderPage(conversation);

    await waitFor(() => expect(api.getConversationRouteBySlug).toHaveBeenCalledWith(slug));
    await waitFor(() => {
      const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
      expect(options.conversationId).toBe(conversation.id);
    });
    expect(cacheDB.getConversationBySlug).not.toHaveBeenCalled();
    expect(cacheDB.getConversation).not.toHaveBeenCalled();
  });

  it('keeps a direct ID route when the authoritative conversation has no slug', async () => {
    const uuidRoute = '123e4567-e89b-42d3-a456-426614174001';
    const uuidConversation = makeConversation({ id: uuidRoute, slug: uuidRoute });
    vi.mocked(api.getConversationRoute).mockResolvedValue({
      id: uuidConversation.id,
      slug: null,
    });

    renderPage(uuidConversation, uuidRoute);

    await waitFor(() => expect(api.getConversationRoute).toHaveBeenCalledWith(uuidRoute));
    expect(api.getConversationRouteBySlug).not.toHaveBeenCalled();
    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
  });

  it('preserves query and message target when canonicalizing an ID route', async () => {
    const uuidRoute = '123e4567-e89b-42d3-a456-426614174002';
    const conversation = makeConversation({ id: uuidRoute, slug: 'canonical-route' });

    renderPage(conversation, uuidRoute, '?keep=route-state#message-missing-target');

    await waitFor(() => expect(api.getConversationRoute).toHaveBeenCalledWith(uuidRoute));
    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId('route-location')).toHaveTextContent(
      '/c/canonical-route?keep=route-state#message-missing-target',
    ));
  });

  it('uses the authoritative route owner when the cached slug owner changed', async () => {
    const authoritativeConversation = makeConversation({ id: 'authoritative-conv' });
    vi.mocked(api.getConversationRouteBySlug).mockResolvedValue({
      id: authoritativeConversation.id,
      slug: authoritativeConversation.slug,
    });
    authoritativeConversations.set(authoritativeConversation.id, authoritativeConversation);

    render(
      <ConversationContext.Provider value={new ConversationStore()}>
        <DraftContext.Provider value={new DraftStore()}>
          <ConversationReadinessProvider>
            <MemoryRouter initialEntries={[`/c/${slug}`]}>
              <Routes>
                <Route path="/c/:slug" element={<DesktopLayout><ConversationPage /></DesktopLayout>} />
              </Routes>
            </MemoryRouter>
          </ConversationReadinessProvider>
        </DraftContext.Provider>
      </ConversationContext.Provider>,
    );

    await waitFor(() => {
      const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
      expect(options.conversationId).toBe(authoritativeConversation.id);
    });
    expect(cacheDB.getConversationBySlug).not.toHaveBeenCalled();
  });

  it('surfaces route failure without a transcript cache fallback', async () => {
    vi.mocked(api.getConversationRouteBySlug).mockRejectedValue(new Error('temporary route failure'));

    render(
      <ConversationContext.Provider value={new ConversationStore()}>
        <DraftContext.Provider value={new DraftStore()}>
          <ConversationReadinessProvider>
            <MemoryRouter initialEntries={[`/c/${slug}`]}>
              <Routes>
                <Route path="/c/:slug" element={<DesktopLayout><ConversationPage /></DesktopLayout>} />
              </Routes>
            </MemoryRouter>
          </ConversationReadinessProvider>
        </DraftContext.Provider>
      </ConversationContext.Provider>,
    );

    expect(await screen.findByText('temporary route failure')).toBeInTheDocument();
    expect(cacheDB.getConversationBySlug).not.toHaveBeenCalled();
  });

  it('keeps validated in-memory history visible when route resolution fails', async () => {
    vi.mocked(api.getConversationRouteBySlug).mockRejectedValue(new Error('temporary route failure'));

    renderPage(makeConversation());

    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    expect(screen.queryByText('temporary route failure')).not.toBeInTheDocument();
  });

  it('rejects metadata-only offline snapshots as unavailable', async () => {
    vi.spyOn(window.navigator, 'onLine', 'get').mockReturnValue(false);
    const store = new ConversationStore();
    const conversation = makeConversation();
    store.upsertSnapshot(conversation.slug, conversation);

    render(
      <ConversationContext.Provider value={store}>
        <DraftContext.Provider value={new DraftStore()}>
          <ConversationReadinessProvider>
            <MemoryRouter initialEntries={[`/c/${slug}`]}>
              <Routes>
                <Route path="/c/:slug" element={<DesktopLayout><ConversationPage /></DesktopLayout>} />
              </Routes>
            </MemoryRouter>
          </ConversationReadinessProvider>
        </DraftContext.Provider>
      </ConversationContext.Provider>,
    );

    expect(await screen.findByText('Conversation unavailable offline')).toBeInTheDocument();
  });

  it('does not send cached reconnect credentials to a different route owner', async () => {
    const staleConversation = makeConversation({ id: 'stale-owner', transcript_generation: 9 });
    const authoritativeConversation = makeConversation({ id: 'authoritative-owner' });
    vi.mocked(api.getConversationRouteBySlug).mockResolvedValue({
      id: authoritativeConversation.id,
      slug: authoritativeConversation.slug,
    });
    authoritativeConversations.set(authoritativeConversation.id, authoritativeConversation);
    const store = new ConversationStore();
    store.dispatch(slug, {
      type: 'set_initial_data',
      conversationId: staleConversation.id,
      conversation: staleConversation,
      messages: [{ ...historyMessage, conversation_id: staleConversation.id }],
      phase: { type: 'idle' },
      contextWindow: { used: 0 },
      transcriptGeneration: 9,
      eventCursorFloor: 7,
    });

    render(
      <ConversationContext.Provider value={store}>
        <DraftContext.Provider value={new DraftStore()}>
          <ConversationReadinessProvider>
            <MemoryRouter initialEntries={[`/c/${slug}`]}>
              <Routes>
                <Route path="/c/:slug" element={<DesktopLayout><ConversationPage /></DesktopLayout>} />
              </Routes>
            </MemoryRouter>
          </ConversationReadinessProvider>
        </DraftContext.Provider>
      </ConversationContext.Provider>,
    );

    await waitFor(() => {
      const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions & {
        getLastAppliedEventSeq?: () => number;
        getTranscriptGeneration?: () => number | null;
      };
      expect(options.conversationId).toBe(authoritativeConversation.id);
      expect(options.getLastAppliedEventSeq?.()).toBe(0);
      expect(options.getTranscriptGeneration?.()).toBeNull();
    });
  });

  it('resolves an offline route when connectivity returns', async () => {
    const online = vi.spyOn(window.navigator, 'onLine', 'get').mockReturnValue(false);
    const conversation = makeConversation();

    renderPage(conversation);
    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    expect(api.getConversationRouteBySlug).not.toHaveBeenCalled();

    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();

    online.mockReturnValue(true);
    act(() => window.dispatchEvent(new Event('online')));

    await waitFor(() => expect(api.getConversationRouteBySlug).toHaveBeenCalledWith(slug));
    await waitFor(() => {
      const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
      expect(options.conversationId).toBe(conversation.id);
    });
  });

  it('keeps cached history provisional until authoritative SSE init replaces it', async () => {
    hooksMockState.useConnection.mockImplementation(useManuallyDrivenConnection);
    const cachedConversation = makeConversation({ transcript_generation: 7 });
    const authoritativeMessage = {
      ...catchUpMessage,
      content: [{ type: 'text', text: 'authoritative SSE tail' }],
    } as Message;

    const { store } = renderPage(cachedConversation);

    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    await waitFor(() => expect(api.getConversationRouteBySlug).toHaveBeenCalledWith(slug));
    const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
    const payload = {
      ...makeConnectionInit(cachedConversation),
      messages: [authoritativeMessage],
      transcriptGeneration: 8,
      transcriptCoverage: 'tail' as const,
    };
    act(() => {
      options.dispatch({ type: 'sse_init', payload });
      options.onValidatedInit?.(payload);
    });

    expect(await screen.findByText('authoritative SSE tail')).toBeInTheDocument();
    expect(screen.queryByText('keep this history visible')).not.toBeInTheDocument();
    expect(store.getSnapshot(slug).transcriptGeneration).toBe(8);
    expect(screen.getByTestId('history-has-older')).toHaveTextContent('yes');
  });

  it('preserves lazy older-history availability across cursor reconnect', async () => {
    hooksMockState.useConnection.mockImplementation(useManuallyDrivenConnection);
    const conversation = makeConversation();
    const { store } = renderPage(conversation);
    await screen.findByText('keep this history visible');
    const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
    const tailPayload = {
      ...makeConnectionInit(conversation),
      transcriptCoverage: 'tail' as const,
    };
    act(() => {
      options.dispatch({ type: 'sse_init', payload: tailPayload });
      options.onValidatedInit?.(tailPayload);
    });
    expect(screen.getByTestId('history-has-older')).toHaveTextContent('yes');

    const preservePayload = {
      ...makeConnectionInit(conversation),
      messages: [],
      transcriptCoverage: 'preserve' as const,
    };
    act(() => {
      options.dispatch({ type: 'sse_init', payload: preservePayload });
      options.onValidatedInit?.(preservePayload);
    });

    expect(store.getSnapshot(slug).transcriptCoverage).toBe('tail');
    expect(screen.getByTestId('history-has-older')).toHaveTextContent('yes');
  });

  it('loads older history lazily from REST after SSE reports tail coverage', async () => {
    hooksMockState.useConnection.mockImplementation(useManuallyDrivenConnection);
    const newest = { ...catchUpMessage, sequence_id: 2 } as Message;
    vi.mocked(api.getConversation).mockResolvedValue({
      conversation: makeConversation(),
      messages: [historyMessage, newest],
      agent_working: false,
      presentation_mode: 'idle',
      context_window_size: 0,
    });
    const { store } = renderPage(makeConversation());
    await screen.findByText('keep this history visible');
    const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions;
    const payload = {
      ...makeConnectionInit(makeConversation()),
      messages: [newest],
      transcriptCoverage: 'tail' as const,
    };
    act(() => {
      options.dispatch({ type: 'sse_init', payload });
      options.onValidatedInit?.(payload);
    });

    fireEvent.click(await screen.findByRole('button', { name: 'Load older messages' }));

    await waitFor(() => expect(api.getConversation).toHaveBeenCalledWith(conversationId));
    expect(await screen.findByText('keep this history visible')).toBeInTheDocument();
    expect(store.getSnapshot(slug).transcriptCoverage).toBe('complete');
  });

  it('provides only the event cursor and transcript generation for reconnect', async () => {
    renderPage(makeConversation({ transcript_generation: 4 }));
    await waitFor(() => expect(hooksMockState.useConnection).toHaveBeenCalled());
    const options = hooksMockState.useConnection.mock.calls.at(-1)?.[0] as ConnectionOptions & {
      getLastAppliedEventSeq?: () => number;
      getTranscriptGeneration?: () => number | null;
    };

    expect(options.getLastAppliedEventSeq).toEqual(expect.any(Function));
    expect(options.getTranscriptGeneration?.()).toBe(4);
    expect(options).not.toHaveProperty('getInitialRequestMode');
  });

});
