import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ProductConversationListRow } from '../api';
import { ApiResponseError, api } from '../api';
import { __testing, refreshProductConversationList } from '../conversation/productConversationList';
import { ConversationListPage } from './ConversationListPage';

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => { resolve = res; });
  return { promise, resolve };
}

const pageMocks = vi.hoisted(() => ({
  refresh: vi.fn().mockResolvedValue(undefined),
  isDesktop: false,
  isOnline: true,
  isReady: true,
  initError: null as string | null,
}));

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api');
  return {
    ...actual,
    api: {
      ...actual.api,
      archiveChain: vi.fn(),
      archiveConversation: vi.fn(),
      closeProductConversation: vi.fn(),
      codexLoginPreflight: vi.fn(),
      listProductConversations: vi.fn(),
      renameProductConversation: vi.fn(),
      deleteChain: vi.fn(),
      deleteConversation: vi.fn(),
    },
  };
});

vi.mock('../hooks', async () => {
  const actual = await vi.importActual<typeof import('../hooks')>('../hooks');
  return {
    ...actual,
    useAutoAuth: () => ({ showAuthPanel: false, setShowAuthPanel: vi.fn() }),
    useIsDesktop: () => pageMocks.isDesktop,
    useModels: () => ({ credentialStatus: 'valid' }),
    useTheme: () => ({ theme: 'dark', toggleTheme: vi.fn() }),
  };
});

vi.mock('../hooks/useAppMachine', () => ({
  useAppMachine: () => ({
    isOnline: pageMocks.isOnline,
    isReady: pageMocks.isReady,
    initError: pageMocks.initError,
    pendingOpsCount: 0,
    queueOperation: vi.fn(),
  }),
}));

vi.mock('../hooks/useToast', () => ({
  useToast: () => ({
    toasts: [],
    dismissToast: vi.fn(),
    showWarning: vi.fn(),
    showError: vi.fn(),
  }),
}));

vi.mock('../conversation', () => ({
  useConversationsList: () => ({ active: [], archived: [] }),
  useConversationsRefresh: () => ({ refresh: pageMocks.refresh }),
}));

vi.mock('../modelsPoller', () => ({
  refreshModels: vi.fn(),
  subscribeModels: () => () => {},
}));

const productConversation = (title = 'Mobile Product'): ProductConversationListRow => ({
  product_conversation_id: 'pc-mobile',
  canonical_route: '/product-conversations/pc-mobile',
  canonical_root: { transcript_row_id: 'root-mobile', slug: 'mobile-product', title },
  lifecycle: { state: 'open', close_action: { availability: 'available' } },
  latest_transcript_row_id: 'latest-mobile',
  updated_at: '2026-01-01T00:00:00Z',
  presentation: { kind: 'state', display_name: title, presentation_mode: 'idle' },
  read_state: { state: 'read' },
  cached_pr: null,
  monitored: false,
  question_with_coordinator_since: null,
});

function touchActivate(element: HTMLElement): void {
  fireEvent.pointerDown(element, { pointerId: 1, pointerType: 'touch', isPrimary: true });
  fireEvent.pointerUp(element, { pointerId: 1, pointerType: 'touch', isPrimary: true });
  fireEvent.click(element, { detail: 1 });
}

describe('ConversationListPage mobile ProductConversation actions', () => {
  beforeEach(() => {
    __testing.reset();
    vi.clearAllMocks();
    pageMocks.refresh.mockResolvedValue(undefined);
    pageMocks.isDesktop = false;
    pageMocks.isOnline = true;
    pageMocks.isReady = true;
    pageMocks.initError = null;
    vi.mocked(api.codexLoginPreflight).mockResolvedValue({} as never);
    vi.mocked(api.listProductConversations).mockResolvedValue({
      product_conversations: [productConversation()],
      coordinator: null, history_count: 0,
    });
  });

  it('stops loading closed conversations when the phone list widens into the desktop layout', async () => {
    vi.mocked(api.listProductConversations).mockResolvedValue({ product_conversations: [], coordinator: null, history_count: 0 });
    const page = () => <MemoryRouter initialEntries={['/']}><ConversationListPage /></MemoryRouter>;
    const { rerender } = render(page());
    fireEvent.click(await screen.findByRole('button', { name: /history/i }));
    await waitFor(() => expect(vi.mocked(api.listProductConversations).mock.lastCall?.[1]).toBe('all'));
    pageMocks.isDesktop = true;
    rerender(page());
    await act(async () => { await refreshProductConversationList(); });
    expect(vi.mocked(api.listProductConversations).mock.lastCall?.[1]).toBe('open');
  });

  it('does not claim to show closed conversations it never loaded', async () => {
    vi.mocked(api.listProductConversations).mockImplementation(async (_signal, lifecycle) => {
      if (lifecycle === 'all') throw new Error('offline');
      return { product_conversations: [productConversation()], coordinator: null, history_count: 3 };
    });
    render(<MemoryRouter initialEntries={['/']}><ConversationListPage /></MemoryRouter>);
    fireEvent.click(await screen.findByRole('button', { name: /history/i }));
    expect(await screen.findByText('Unable to load closed conversations — offline')).toBeInTheDocument();
    const notice = document.querySelectorAll('.list-refresh-notice');
    expect(notice).toHaveLength(1);
    const header = screen.getByRole('button', { name: /history/i });
    expect(header.compareDocumentPosition(notice[0]!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(notice[0]!.compareDocumentPosition(document.querySelector('#conv-list')!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.queryByText('No History conversations')).toBeNull();
  });

  it('loads closed conversations only when History is chosen', async () => {
    const closed = productConversation();
    closed.lifecycle = { state: 'history' } as ProductConversationListRow['lifecycle'];
    vi.mocked(api.listProductConversations).mockImplementation(async (_signal, lifecycle) => ({
      product_conversations: lifecycle === 'all' ? [closed] : [], coordinator: null, history_count: 1,
    }));
    render(<MemoryRouter initialEntries={['/']}><ConversationListPage /></MemoryRouter>);
    const history = await screen.findByRole('button', { name: /history/i });
    expect(history).toHaveTextContent('1');
    expect(vi.mocked(api.listProductConversations).mock.calls.map((call) => call[1])).not.toContain('all');

    fireEvent.click(history);
    expect(await screen.findByText(closed.canonical_root.title!)).toBeInTheDocument();
    expect(vi.mocked(api.listProductConversations).mock.lastCall?.[1]).toBe('all');
  });

  it('keeps a ready mobile page loading until an uncached product-list request succeeds', async () => {
    const request = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    vi.mocked(api.listProductConversations).mockReturnValue(request.promise);
    pageMocks.isReady = true;
    pageMocks.refresh.mockResolvedValue(undefined);

    render(<MemoryRouter initialEntries={['/']}><ConversationListPage /></MemoryRouter>);
    expect(screen.getByTitle('Loading conversations')).toBeInTheDocument();
    expect(screen.queryByText('No Open conversations')).toBeNull();
    expect(pageMocks.refresh).toHaveBeenCalled();

    await act(async () => request.resolve({ product_conversations: [], coordinator: null, history_count: 0 }));
    expect(screen.queryByTitle('Loading conversations')).toBeNull();
    expect(screen.getByText('No Open conversations')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('shows an initial load failure without claiming cached or empty data, then retries to real empty success', async () => {
    const retry = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    vi.mocked(api.listProductConversations)
      .mockRejectedValueOnce(new Error('offline'))
      .mockReturnValueOnce(retry.promise);
    pageMocks.isReady = true;
    pageMocks.refresh.mockResolvedValue(undefined);

    render(<MemoryRouter initialEntries={['/']}><ConversationListPage /></MemoryRouter>);
    expect(await screen.findByRole('status')).toHaveTextContent('Unable to load conversations — offline');
    expect(screen.queryByText(/Showing cached conversations/)).toBeNull();
    expect(screen.queryByText('No Open conversations')).toBeNull();

    const region = screen.getByRole('status');
    const button = screen.getByRole('button', { name: 'Retry' });
    button.focus();
    fireEvent.click(button);
    expect(screen.getByRole('status')).toBe(region);
    expect(button).toHaveFocus();
    expect(button).toHaveTextContent('Retrying…');
    expect(document.querySelector('#conv-list')).toHaveTextContent('Loading conversations');
    await act(async () => retry.resolve({ product_conversations: [], coordinator: null, history_count: 0 }));
    expect(screen.queryByTitle('Loading conversations')).toBeNull();
    expect(screen.getByText('No Open conversations')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('orders the pinned mobile header as toolbar, Ember, then Open and History', async () => {
    render(<MemoryRouter initialEntries={['/']}><ConversationListPage /></MemoryRouter>);

    const open = await screen.findByRole('button', { name: 'Open' });
    const pinnedHeader = open.closest<HTMLElement>('.conversation-list-pinned-header')!;
    const toolbar = pinnedHeader.querySelector<HTMLElement>('.conversation-list-header')!;
    const history = within(pinnedHeader).getByRole('button', { name: /History/ });
    const ember = pinnedHeader.querySelector<HTMLElement>('.ember-entry')!;
    expect(toolbar.compareDocumentPosition(ember) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(ember.compareDocumentPosition(open) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(open.compareDocumentPosition(history) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('keeps Ember visible in the pinned header while the conversation list is loading', async () => {
    pageMocks.isReady = false;
    vi.mocked(api.listProductConversations).mockReturnValue(new Promise(() => {}));
    render(<MemoryRouter initialEntries={['/']}><ConversationListPage /></MemoryRouter>);

    const ember = await screen.findByRole('button', { name: 'Open Ember' });
    const pinnedHeader = ember.closest('.conversation-list-pinned-header');
    expect(pinnedHeader).toBeInTheDocument();
    expect(pinnedHeader?.querySelector('.conversation-list-header')).toBeInTheDocument();
    expect(screen.getByTitle('Loading conversations')).toBeInTheDocument();
  });

  it('keeps Ember navigation available when local storage initialization fails', async () => {
    pageMocks.isReady = false;
    pageMocks.initError = 'IndexedDB unavailable';
    render(
      <MemoryRouter initialEntries={['/']}>
        <Routes>
          <Route path="/" element={<ConversationListPage />} />
          <Route path="/global" element={<h1>Ember destination</h1>} />
        </Routes>
      </MemoryRouter>,
    );

    expect(screen.getByRole('heading', { name: 'Storage Error' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Refresh Page' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Open Ember' }));
    expect(await screen.findByRole('heading', { name: 'Ember destination' })).toBeInTheDocument();
  });

  it('renames through the production mobile list touch target', async () => {
    const renamed = productConversation('Renamed on Mobile');
    vi.mocked(api.renameProductConversation).mockResolvedValue(renamed);
    render(<MemoryRouter><ConversationListPage /></MemoryRouter>);

    touchActivate(await screen.findByRole('button', { name: 'Actions for conversation Mobile Product' }));
    touchActivate(await screen.findByRole('button', { name: 'Rename conversation Mobile Product' }));
    const input = screen.getByRole('textbox');
    fireEvent.change(input, { target: { value: 'Renamed on Mobile' } });
    vi.mocked(api.listProductConversations).mockResolvedValue({ product_conversations: [renamed], coordinator: null, history_count: 0 });
    touchActivate(screen.getByRole('button', { name: 'Rename' }));

    await waitFor(() => expect(api.renameProductConversation).toHaveBeenCalledWith(
      'pc-mobile',
      'Renamed on Mobile',
    ));
    expect(await screen.findByText('Renamed on Mobile')).toBeInTheDocument();
  });

  it('does not offer ProductConversation Close while the mobile page is offline', async () => {
    pageMocks.isOnline = false;
    render(<MemoryRouter><ConversationListPage /></MemoryRouter>);

    expect(await screen.findByText('Mobile Product')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Close conversation Mobile Product' })).toBeNull();
  });

  it.each(['open', 'history'] as const)('restores Actions focus after %s confirmation cancellation', async (state) => {
    if (state === 'history') vi.mocked(api.listProductConversations).mockResolvedValue({ product_conversations: [{ ...productConversation(), lifecycle: { state: 'history' } }], coordinator: null, history_count: 1 });
    render(<MemoryRouter><ConversationListPage /></MemoryRouter>);
    if (state === 'history') fireEvent.click(await screen.findByRole('button', { name: 'History 1' }));
    const trigger = await screen.findByRole('button', { name: 'Actions for conversation Mobile Product' });
    trigger.focus();
    fireEvent.click(trigger);
    const action = screen.getByRole('button', { name: `${state === 'history' ? 'Delete' : 'Close'} conversation Mobile Product` });
    action.focus();
    fireEvent.click(action);
    const cancel = screen.getByRole('button', { name: 'Cancel' });
    expect(cancel).toHaveFocus();
    fireEvent.click(cancel);
    expect(trigger).toHaveFocus();
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
    expect(api.closeProductConversation).not.toHaveBeenCalled();
    expect(api.deleteChain).not.toHaveBeenCalled();
  });

  it('uses aggregate deletion for History with one parent transcript', async () => {
    const history = {
      ...productConversation(),
      lifecycle: { state: 'history' as const },
      latest_transcript_row_id: 'root-mobile',
    };
    vi.mocked(api.listProductConversations).mockResolvedValue({ product_conversations: [history], coordinator: null, history_count: 1 });
    vi.mocked(api.deleteChain).mockResolvedValue({
      success: true,
      outcome: {
        type: 'deleted',
        deleted_conversation_ids: ['root-mobile', 'agent-mobile'],
      },
    });
    render(<MemoryRouter><ConversationListPage /></MemoryRouter>);

    touchActivate(await screen.findByRole('button', { name: 'History 1' }));
    touchActivate(await screen.findByRole('button', { name: 'Actions for conversation Mobile Product' }));
    touchActivate(await screen.findByRole('button', { name: 'Delete conversation Mobile Product' }));
    touchActivate(screen.getByRole('button', { name: 'Delete' }));

    await waitFor(() => expect(api.deleteChain).toHaveBeenCalledWith('root-mobile'));
    expect(api.deleteConversation).not.toHaveBeenCalled();
  });

  it('treats an authoritative 404 while deleting History as completed', async () => {
    const history = {
      ...productConversation(),
      lifecycle: { state: 'history' as const },
      latest_transcript_row_id: 'successor-mobile',
    };
    vi.mocked(api.listProductConversations).mockResolvedValue({ product_conversations: [history], coordinator: null, history_count: 1 });
    vi.mocked(api.deleteChain).mockRejectedValue(new ApiResponseError('gone', 404));
    render(<MemoryRouter><ConversationListPage /></MemoryRouter>);

    touchActivate(await screen.findByRole('button', { name: 'History 1' }));
    touchActivate(await screen.findByRole('button', { name: 'Actions for conversation Mobile Product' }));
    touchActivate(await screen.findByRole('button', { name: 'Delete conversation Mobile Product' }));
    touchActivate(screen.getByRole('button', { name: 'Delete' }));

    await waitFor(() => expect(api.deleteChain).toHaveBeenCalledWith('root-mobile'));
    await waitFor(() => expect(screen.queryByText(/gone/)).toBeNull());
    expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull();
  });

  it('removes deleted History locally when the invalidation refresh fails', async () => {
    const history = {
      ...productConversation(),
      lifecycle: { state: 'history' as const },
      latest_transcript_row_id: 'successor-mobile',
    };
    vi.mocked(api.listProductConversations)
      .mockResolvedValueOnce({ product_conversations: [history], coordinator: null, history_count: 1 })
      .mockResolvedValueOnce({ product_conversations: [history], coordinator: null, history_count: 1 })
      .mockRejectedValueOnce(new Error('refresh failed'));
    vi.mocked(api.deleteChain).mockResolvedValue({
      success: true,
      outcome: {
        type: 'deleted',
        deleted_conversation_ids: ['root-mobile', 'agent-mobile'],
      },
    });
    const hardDeleted = vi.fn();
    window.addEventListener('phoenix:conversation-hard-deleted', hardDeleted, { once: true });
    render(<MemoryRouter><ConversationListPage /></MemoryRouter>);

    touchActivate(await screen.findByRole('button', { name: 'History 1' }));
    touchActivate(await screen.findByRole('button', { name: 'Actions for conversation Mobile Product' }));
    touchActivate(await screen.findByRole('button', { name: 'Delete conversation Mobile Product' }));
    touchActivate(screen.getByRole('button', { name: 'Delete' }));

    await waitFor(() => expect(api.deleteChain).toHaveBeenCalledWith('root-mobile'));
    await waitFor(() => expect(screen.queryByText('Mobile Product')).toBeNull());
    expect(hardDeleted).toHaveBeenCalledWith(expect.objectContaining({
      detail: {
        conversationId: 'pc-mobile',
        deletedConversationIds: ['root-mobile', 'agent-mobile'],
      },
    }));
  });

  it('closes through the production mobile list touch target and aggregate confirmation', async () => {
    vi.mocked(api.closeProductConversation).mockResolvedValue(undefined);
    vi.mocked(api.listProductConversations).mockResolvedValue({
      product_conversations: [{ ...productConversation(), latest_transcript_row_id: 'root-mobile' }],
      coordinator: null, history_count: 0,
    });
    render(<MemoryRouter><ConversationListPage /></MemoryRouter>);

    touchActivate(await screen.findByRole('button', { name: 'Actions for conversation Mobile Product' }));
    touchActivate(await screen.findByRole('button', { name: 'Close conversation Mobile Product' }));
    expect(screen.getByText(/moves the conversation to read-only History and stops its active work/)).toBeInTheDocument();
    touchActivate(screen.getByRole('button', { name: 'Close' }));

    await waitFor(() => expect(api.closeProductConversation).toHaveBeenCalledWith('pc-mobile'));
  });
});
