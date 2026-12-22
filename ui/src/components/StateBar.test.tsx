import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor, fireEvent, within, act } from '@testing-library/react';
import type { ComponentProps } from 'react';
import { MemoryRouter, useLocation } from 'react-router-dom';
import type { ConversationPrStatusHandle } from '../hooks/useConversationPrStatus';
import { StateBar } from './StateBar';
import type { Reminder } from '../generated/Reminder';
import type { ReminderOverview } from '../generated/ReminderOverview';
import { formatReminderWakeTime } from '../reminders/reminderTime';
import { useGlobalKeyboardShortcuts } from '../hooks/useKeyboardNav';
import { FocusScopeProvider } from '../hooks/useFocusScope';
import { claimTopmostEscape } from '../hooks/topmostEscape';
import { api, type AssociatedPrStatusEnvelope, type Conversation, type ConversationState, type ModelInfo, type PrStatusResponse } from '../api';

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>();
  return {
    ...actual,
    api: {
      ...actual.api,
      getPrStatus: vi.fn(),
      createPrAutoFixContext: vi.fn(),
      getConversationUsage: vi.fn(),
      listReminders: vi.fn(),
      manageReminder: vi.fn(),
    },
  };
});

beforeAll(() => {
  if (!window.matchMedia) {
    Object.defineProperty(window, 'matchMedia', {
      writable: true,
      value: vi.fn().mockImplementation((query: string) => ({
        matches: false,
        media: query,
        onchange: null,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
        addListener: vi.fn(),
        removeListener: vi.fn(),
        dispatchEvent: vi.fn(),
      })),
    });
  }
});

  beforeEach(() => {
  vi.clearAllMocks();
  setMobileViewport(false);
  (api.getPrStatus as ReturnType<typeof vi.fn>).mockResolvedValue(mockPrStatus({ found: false }));
  (api.createPrAutoFixContext as ReturnType<typeof vi.fn>).mockResolvedValue({
    artifact_path: '.phoenix/pr-context/pr-12.json',
    pr_number: 12,
    message: 'Address `.phoenix/pr-context/pr-12.json`',
  });
  (api.getConversationUsage as ReturnType<typeof vi.fn>).mockResolvedValue({
    own: { input_tokens: 0, cache_creation_tokens: 0, cache_read_tokens: 0, output_tokens: 0, turns: 0 },
    total: { input_tokens: 0, cache_creation_tokens: 0, cache_read_tokens: 0, output_tokens: 0, turns: 0 },
  });
  (api.listReminders as ReturnType<typeof vi.fn>).mockResolvedValue(overview([]));
  (api.manageReminder as ReturnType<typeof vi.fn>).mockResolvedValue(undefined);
});

function makeConversation(overrides: Partial<Conversation> = {}): Conversation {
  return {
    id: 'conv-1',
    slug: 'track-pr-status',
    model: 'claude-sonnet-5-5',
    cwd: '/repo/.phoenix/worktrees/conv-1',
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
    message_count: 3,
    state: { type: 'idle' },
    branch_name: 'task-123-pr-status',
    base_branch: 'main',
    worktree_path: '/repo/.phoenix/worktrees/conv-1',
    task_title: 'Track PR status',
    conv_mode_label: 'Work',
    browser_session_active: false,
    terminal_uses_tmux: false,
    work_scope_key: 'worktree:/repo/.phoenix/worktrees/conv-1',
    ...overrides,
  };
}

function renderStateBar({
  conversation = makeConversation(),
  convState = { type: 'idle' } as const,
  contextWindowUsed = 0,
  modelContextWindow = 200_000,
  continuation,
  prStatus,
  connectionState = 'connected',
  connectionAttempt = 0,
  phaseStateUpdatedAt,
  lastSseEventAt,
  lastSseEventAtRef,
  firstByteRequestId,
  turnRetryContext,
  onOpenFiles,
  terminalLauncher,
  workspaceAction,
  availableModels,
  onUpgradeModel,
  conversationExtension,
  displayName,
  reminders,
}: {
  conversation?: Conversation;
  convState?: ComponentProps<typeof StateBar>['convState'];
  contextWindowUsed?: number;
  modelContextWindow?: number;
  continuation?: ComponentProps<typeof StateBar>['continuation'];
  prStatus?: PrStatusResponse;
  connectionState?: ComponentProps<typeof StateBar>['connectionState'];
  connectionAttempt?: number;
  phaseStateUpdatedAt?: number | null;
  lastSseEventAt?: number;
  lastSseEventAtRef?: ComponentProps<typeof StateBar>['lastSseEventAtRef'];
  firstByteRequestId?: string | null;
  turnRetryContext?: ComponentProps<typeof StateBar>['turnRetryContext'];
  onOpenFiles?: ComponentProps<typeof StateBar>['onOpenFiles'];
  workspaceAction?: ComponentProps<typeof StateBar>['workspaceAction'];
  terminalLauncher?: ComponentProps<typeof StateBar>['terminalLauncher'];
  availableModels?: ComponentProps<typeof StateBar>['availableModels'];
  onUpgradeModel?: ComponentProps<typeof StateBar>['onUpgradeModel'];
  conversationExtension?: ComponentProps<typeof StateBar>['conversationExtension'];
  displayName?: string;
  reminders?: ComponentProps<typeof StateBar>['reminders'];
} = {}) {
  const props: ComponentProps<typeof StateBar> = {
    conversation,
    convState,
    connectionState,
    connectionAttempt,
    nextRetryIn: null,
    contextWindowUsed,
    modelContextWindow,
  };
  if (displayName !== undefined) {
    props.displayName = displayName;
  }
  if (onOpenFiles !== undefined) {
    props.onOpenFiles = onOpenFiles;
  }
  if (workspaceAction !== undefined) {
    props.workspaceAction = workspaceAction;
  }
  if (terminalLauncher !== undefined) {
    props.terminalLauncher = terminalLauncher;
  }
  if (availableModels !== undefined) {
    props.availableModels = availableModels;
  }
  if (onUpgradeModel !== undefined) {
    props.onUpgradeModel = onUpgradeModel;
  }
  if (conversationExtension !== undefined) {
    props.conversationExtension = conversationExtension;
  }
  if (continuation) {
    props.continuation = continuation;
  }
  if (reminders !== undefined) {
    props.reminders = reminders;
  }
  if (prStatus) {
    props.prStatusHandle = makePrStatusHandle(prStatus, prStatus.selection ?? null);
  }
  if (phaseStateUpdatedAt !== undefined) {
    props.phaseStateUpdatedAt = phaseStateUpdatedAt;
  }
  if (lastSseEventAt !== undefined) {
    props.lastSseEventAtRef = { current: lastSseEventAt };
  }
  if (lastSseEventAtRef !== undefined) {
    props.lastSseEventAtRef = lastSseEventAtRef;
  }
  if (firstByteRequestId !== undefined) {
    props.firstByteRequestId = firstByteRequestId;
  }
  if (turnRetryContext !== undefined) {
    props.turnRetryContext = turnRetryContext;
  }
  return render(
    <MemoryRouter>
      <StateBar {...props} />
    </MemoryRouter>,
  );
}

it.each([false, true])('mounts the workspace action in expanded details (compact: %s)', compact => {
  setMobileViewport(compact);
  renderStateBar({ workspaceAction: <button type="button">Show in Finder</button> });
  const name = 'Show in Finder';
  expect(screen.queryByRole('button', { name })).not.toBeInTheDocument();
  const toggle = (expanded: boolean) => compact
    ? screen.getAllByRole('button', { name: expanded ? /collapse status bar/i : /expand status bar/i })[0]!
    : screen.getByRole('button', { name: 'Details' });
  fireEvent.click(toggle(false));
  expect(screen.getByRole('button', { name })).toBeVisible();
  fireEvent.click(toggle(true));
  expect(screen.queryByRole('button', { name })).not.toBeInTheDocument();
});

describe('StateBar conversation extension', () => {
  it('shows a display name without mutating the persisted conversation slug', () => {
    const conversation = makeConversation({ slug: 'persisted-slug' });
    const { container } = renderStateBar({ conversation, displayName: 'Friendly display name' });
    expect(container.querySelector('.slug-text')).toHaveTextContent('Friendly display name');
    expect(conversation.slug).toBe('persisted-slug');
  });
  it('reveals extension recovery details when attention is required', () => {
    setMobileViewport(true);
    renderStateBar({
      conversationExtension: {
        summary: <span>Auto On · Failed</span>,
        details: <div>Retry automatic continuation</div>,
        attention: 'admission-failed:row',
      },
    });

    expect(screen.getByText('Retry automatic continuation')).toBeVisible();
    expect(document.querySelector('.statebar-chevron')).toHaveAttribute('aria-expanded', 'true');
  });

  it('uses the existing mobile expansion control for extension details', () => {
    setMobileViewport(true);
    renderStateBar({
      conversationExtension: {
        summary: <span>Watching 2 Running 1 Auto On</span>,
        details: <div>Global activity details</div>,
      },
    });

    expect(document.querySelector('.statebar-mobile-status .state-text')).toHaveTextContent('ready');
    expect(screen.getByText('Watching 2 Running 1 Auto On')).not.toBeVisible();
    expect(screen.getByText('Global activity details')).not.toBeVisible();

    fireEvent.click(document.querySelector('.statebar-chevron')!);

    expect(screen.getByText('Global activity details')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Collapse status bar' })).toHaveAttribute('aria-expanded', 'true');
    expect(document.querySelector('.statebar-mobile-status .state-text')).toHaveTextContent('ready');
    expect(screen.getByText('Watching 2 Running 1 Auto On')).toBeVisible();
  });

  it.each([
    [{ type: 'llm_requesting', attempt: 1 } as const, 'connected'],
    [{ type: 'awaiting_task_approval', title: 'Approve', priority: 'P1', plan: 'Proceed' } as const, 'connected'],
    [{ type: 'error', message: 'failed', error_kind: 'server_error' } as const, 'connected'],
    [{ type: 'idle' } as const, 'offline'],
    [{ type: 'idle' } as const, 'reconnecting'],
  ] as const)('shares standard phase/connection projection with subscriptions', (convState, connectionState) => {
    setMobileViewport(true);
    const ordinary = renderStateBar({ convState, connectionState });
    const expected = ordinary.container.querySelector('.statebar-mobile-status .state-text')?.textContent;
    const dot = ordinary.container.querySelector('.statebar-mobile-status .dot')?.className;
    ordinary.unmount();
    const global = renderStateBar({ convState, connectionState, conversationExtension: { summary: <span>Watching 3</span>, details: <div>Watch details</div> } });
    expect(global.container.querySelector('.statebar-mobile-status .state-text')?.textContent).toBe(expected);
    expect(global.container.querySelector('.statebar-mobile-status .dot')?.className).toBe(dot);
    fireEvent.click(document.querySelector('.statebar-chevron')!);
    expect(screen.getByText('Watching 3')).toBeVisible();
    expect(global.container.querySelector('.statebar-mobile-status .state-text')?.textContent).toBe(expected);
  });
});

describe('ordinary compact conversation status', () => {
  it.each([
    [{ type: 'llm_requesting', attempt: 1 } as const, 'model wait'],
    [{ type: 'awaiting_task_approval', title: 'Approve task', priority: 'P1', plan: 'Proceed' } as const, 'needs approval'],
    [{ type: 'error', message: 'failed', error_kind: 'server_error' } as const, 'error'],
  ])('preserves the derived connected status for %j', (convState, label) => {
    setMobileViewport(true);
    renderStateBar({ convState });

    expect(screen.getByText(label)).toBeVisible();
    expect(screen.queryByText('Connected')).not.toBeInTheDocument();
  });

  it('does not duplicate ordinary status after expansion', () => {
    setMobileViewport(true);
    renderStateBar({ convState: { type: 'idle' } });

    fireEvent.click(document.querySelector('.statebar-chevron')!);

    expect(screen.getAllByText('ready')).toHaveLength(1);
  });

  it('keeps the reconnect label short and discloses the frozen activity in the drawer', () => {
    setMobileViewport(true);
    const { container } = renderStateBar({
      connectionState: 'reconnecting',
      connectionAttempt: 12,
      convState: { type: 'llm_requesting', attempt: 1 },
      phaseStateUpdatedAt: Date.now() - 12_000,
    });

    const status = container.querySelector('.statebar-mobile-status');
    expect(status).not.toHaveClass('statebar-mobile-status--transport');
    expect(status).toHaveTextContent(/^reconnecting$/);
    expect(status?.querySelector('.state-text__elapsed')).toBeNull();
    fireEvent.click(document.querySelector('.statebar-chevron')!);
    expect(screen.getByRole('region', { name: 'Runtime and context' })).toHaveTextContent(
      /reconnecting \(12\).*last: awaiting LLM response 1\ds/,
    );
  });

  it('preserves the ordinary disconnected status', () => {
    setMobileViewport(true);
    renderStateBar({ connectionState: 'offline' });

    expect(screen.getByText('offline')).toBeVisible();
    expect(screen.queryByText('Disconnected')).not.toBeInTheDocument();
  });
});

describe('mobile terminal launcher', () => {
  it('reveals terminal status only in expanded details and opens it directly', () => {
    setMobileViewport(true);
    const onOpen = vi.fn();
    const buttonRef = { current: null };
    renderStateBar({
      terminalLauncher: {
        status: { activity: 'running', unreadLines: 3, cwd: '/repo/worktree' },
        onOpen,
        buttonRef,
      },
    });

    expect(screen.queryByRole('button', { name: /Open terminal/ })).not.toBeInTheDocument();
    fireEvent.click(document.querySelector('.statebar-chevron')!);

    const launcher = screen.getByRole('button', {
      name: 'Open terminal, running, /repo/worktree, 3 unread lines',
    });
    expect(launcher).toHaveTextContent('Terminal');
    expect(launcher).toHaveTextContent('/repo/worktree');
    expect(launcher).toHaveTextContent('+3');
    fireEvent.click(launcher);
    expect(onOpen).toHaveBeenCalledOnce();
  });
});

function overview(reminders: Reminder[], awaiting_admission = 0): ReminderOverview {
  return { reminders, awaiting_admission };
}

describe('StateBar next-wake reminder item', () => {
  const NOW = Date.parse('2030-01-01T12:00:00Z');
  function reminder(overrides: Partial<Reminder> = {}): Reminder {
    return { id: 'rem-1', product_conversation_id: 'product-1', text: 'Check the deploy',
      due_at_us: Date.parse('2030-01-01T19:30:00Z') * 1000, timezone: 'UTC',
      revision: 1, created_at_us: 1, state: { kind: 'scheduled' }, ...overrides };
  }
  const listReminders = () => api.listReminders as ReturnType<typeof vi.fn>;
  const glyph = () => document.querySelector('.statebar-reminder--glyph');
  const at = (iso: string) => formatReminderWakeTime(reminder({ due_at_us: Date.parse(iso) * 1000 }), NOW);
  const WAKE = () => at('2030-01-01T19:30:00Z');
  beforeEach(() => { vi.spyOn(Date, 'now').mockReturnValue(NOW); });
  afterEach(() => { vi.mocked(Date.now).mockRestore(); });

  describe.each([
    { layout: 'desktop', mobile: false },
    { layout: 'mobile', mobile: true },
  ])('$layout', ({ mobile }) => {
    beforeEach(() => { setMobileViewport(mobile); });

    it('shows the next wake time when a reminder is scheduled', async () => {
      listReminders().mockResolvedValue(overview([
        reminder({ id: 'later', due_at_us: Date.parse('2030-01-01T21:00:00Z') * 1000 }),
        reminder(),
        reminder({ id: 'gone', due_at_us: Date.parse('2030-01-01T13:00:00Z') * 1000, state: { kind: 'cancelled', cancelled_at_us: 2 } }),
      ]));
      renderStateBar({ reminders: { conversationId: 'conv-1', readOnly: false } });
      if (mobile) {
        await waitFor(() => expect(glyph()).toHaveTextContent(WAKE()));
        expect(screen.queryByText('Check the deploy')).not.toBeInTheDocument();
        fireEvent.click(document.querySelector('.statebar-chevron')!);
        const drawer = screen.getByRole('region', { name: 'Reminders' });
        expect(within(drawer).getAllByText('Check the deploy')).toHaveLength(2);
        expect(within(drawer).getAllByRole('button', { name: 'Cancel reminder' })).toHaveLength(2);
      } else {
        const item = await screen.findByRole('button', { name: `next wake ${WAKE()}` });
        expect(item).toHaveAttribute('aria-expanded', 'false');
        expect(screen.queryByText('Check the deploy')).not.toBeInTheDocument();
        fireEvent.click(item);
        const popover = screen.getByRole('dialog', { name: 'Reminders' });
        expect(within(popover).getAllByText('Check the deploy')).toHaveLength(2);
        expect(within(popover).getAllByRole('button', { name: 'Cancel reminder' })).toHaveLength(2);
      }
    });

    it('renders nothing when no reminder is scheduled or due', async () => {
      listReminders().mockResolvedValue(overview([reminder({ state: { kind: 'cancelled', cancelled_at_us: 2 } })]));
      renderStateBar({ reminders: { conversationId: 'conv-1', readOnly: false } });
      await waitFor(() => expect(api.listReminders).toHaveBeenCalledWith('conv-1', expect.anything()));
      await act(async () => {});
      expect(document.querySelector('.statebar-reminder')).not.toBeInTheDocument();
      if (mobile) {
        fireEvent.click(document.querySelector('.statebar-chevron')!);
        expect(screen.queryByRole('region', { name: 'Reminders' })).not.toBeInTheDocument();
      }
    });

    it('combines due reminders and the next wake into one item', async () => {
      listReminders().mockResolvedValue(overview([
        reminder({ id: 'd1', state: { kind: 'due', occurred_at_us: 2 } }),
        reminder({ id: 'd2', text: 'Second', state: { kind: 'due', occurred_at_us: 3 } }),
        reminder({ id: 's1' }),
      ], 51));
      renderStateBar({ reminders: { conversationId: 'conv-1', readOnly: false } });
      if (mobile) {
        await waitFor(() => expect(glyph()).toHaveTextContent(`51 due · ${WAKE()}`));
      } else {
        expect(await screen.findByRole('button', { name: `51 due · next wake ${WAKE()}` })).toHaveClass('statebar-reminder--due');
      }
      expect(document.querySelectorAll('.statebar-reminder')).toHaveLength(1);
    });

    it('keeps accepted occurrences in reminder history without reporting a wake', async () => {
      const history = Array.from({ length: 50 }, (_, i) => reminder({ id: `past-${i}`, state: { kind: 'due', occurred_at_us: 2 } }));
      listReminders().mockResolvedValue(overview(history));
      renderStateBar({ reminders: { conversationId: 'conv-1', readOnly: false } });
      if (mobile) {
        await waitFor(() => expect(api.listReminders).toHaveBeenCalled());
        await act(async () => {});
        expect(glyph()).toBeNull();
        fireEvent.click(document.querySelector('.statebar-chevron')!);
        expect(within(screen.getByRole('region', { name: 'Reminders' })).getAllByText('Deadline reached')).toHaveLength(50);
      } else {
        const historyButton = await screen.findByRole('button', { name: 'Reminder history' });
        expect(historyButton).not.toHaveClass('statebar-reminder--due');
        fireEvent.click(historyButton);
        expect(within(screen.getByRole('dialog', { name: 'Reminders' })).getAllByText('Deadline reached')).toHaveLength(50);
      }
    });

    it('lists reminders read-only with cancel disabled', async () => {
      listReminders().mockResolvedValue(overview([reminder()]));
      renderStateBar({ reminders: { conversationId: 'conv-1', readOnly: true } });
      if (mobile) {
        await waitFor(() => expect(glyph()).toHaveTextContent(WAKE()));
        fireEvent.click(document.querySelector('.statebar-chevron')!);
      } else {
        fireEvent.click(await screen.findByRole('button', { name: `next wake ${WAKE()}` }));
      }
      expect(screen.getAllByText('Check the deploy').length).toBeGreaterThan(0);
      const cancel = screen.getByRole('button', { name: 'Cancel reminder' });
      expect(cancel).toBeDisabled();
      fireEvent.click(cancel);
      expect(api.manageReminder).not.toHaveBeenCalled();
    });

    it('does not read reminders for a conversation without a reminder owner', async () => {
      renderStateBar();
      await act(async () => {});
      expect(api.listReminders).not.toHaveBeenCalled();
      expect(document.querySelector('.statebar-reminder')).not.toBeInTheDocument();
    });
  });

  it('places the mobile reminder list beside the terminal launcher', async () => {
    setMobileViewport(true);
    listReminders().mockResolvedValue(overview([reminder()]));
    renderStateBar({
      reminders: { conversationId: 'conv-1', readOnly: false },
      terminalLauncher: { status: { activity: 'idle', unreadLines: 0, cwd: '/repo' }, onOpen: vi.fn(), buttonRef: { current: null } },
    });
    await waitFor(() => expect(glyph()).toHaveTextContent(WAKE()));
    fireEvent.click(document.querySelector('.statebar-chevron')!);
    const drawer = screen.getByRole('region', { name: 'Reminders' });
    expect(drawer.nextElementSibling).toHaveAttribute('aria-label', 'Terminal');
  });

  it('moves focus into the popover, closes on Escape from inside it, and cancels through it', async () => {
    const later = reminder({ id: 'rem-2', text: 'Later one', due_at_us: reminder().due_at_us + 3_600_000_000 });
    listReminders().mockResolvedValueOnce(overview([reminder(), later])).mockResolvedValue(overview([later]));
    renderStateBar({ reminders: { conversationId: 'conv-1', readOnly: false } });
    const item = await screen.findByRole('button', { name: `next wake ${WAKE()}` });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    fireEvent.click(item);
    const dialog = screen.getByRole('dialog', { name: 'Reminders' });
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(item).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(item).toHaveFocus();
    fireEvent.click(item);
    const cancel = screen.getAllByRole('button', { name: 'Cancel reminder' })[0]!;
    act(() => { cancel.focus(); });
    fireEvent.click(cancel);
    await waitFor(() => expect(api.manageReminder).toHaveBeenCalledWith('conv-1', 'rem-1', 'cancel', 1, undefined));
    await waitFor(() => expect(screen.queryByText('Check the deploy')).not.toBeInTheDocument());
    expect(cancel).not.toBeInTheDocument();
    const after = screen.getByRole('dialog', { name: 'Reminders' });
    await waitFor(() => expect(after.contains(document.activeElement)).toBe(true));
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(document.querySelector('.statebar-reminder')).toHaveFocus();
  });

  it('ignores Escape outside the popover and closes when focus moves elsewhere', async () => {
    listReminders().mockResolvedValue(overview([reminder()]));
    render(<MemoryRouter><input aria-label="elsewhere" />
      <StateBar conversation={makeConversation()} convState={{ type: 'idle' }} connectionState="connected" connectionAttempt={0}
        nextRetryIn={null} contextWindowUsed={0} modelContextWindow={200_000} reminders={{ conversationId: 'conv-1', readOnly: false }} />
    </MemoryRouter>);
    const item = await screen.findByRole('button', { name: `next wake ${WAKE()}` });
    fireEvent.click(item);
    const outside = screen.getByLabelText('elsewhere');
    fireEvent.keyDown(outside, { key: 'Escape' });
    expect(screen.getByRole('dialog', { name: 'Reminders' })).toBeInTheDocument();
    act(() => { outside.focus(); });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(item).toHaveAttribute('aria-expanded', 'false');
  });

  it('leaves the global Escape-to-list shortcut working while the popover is closed', async () => {
    listReminders().mockResolvedValue(overview([reminder()]));
    function Location() { return <output data-testid="path">{useLocation().pathname}</output>; }
    function Shortcuts() { useGlobalKeyboardShortcuts(); return null; }
    render(<FocusScopeProvider><MemoryRouter initialEntries={['/c/track-pr-status']}>
      <Shortcuts /><Location />
      <StateBar conversation={makeConversation()} convState={{ type: 'idle' }} connectionState="connected" connectionAttempt={0}
        nextRetryIn={null} contextWindowUsed={0} modelContextWindow={200_000} reminders={{ conversationId: 'conv-1', readOnly: false }} />
    </MemoryRouter></FocusScopeProvider>);
    const item = await screen.findByRole('button', { name: `next wake ${WAKE()}` });
    fireEvent.click(item);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
    expect(screen.getByTestId('path')).toHaveTextContent('/c/track-pr-status');
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(screen.getByTestId('path')).toHaveTextContent('/');
    expect(screen.getByTestId('path').textContent).toBe('/');
  });

  it('gives a claimed Escape to the rail hover card before the details popover', () => {
    renderStateBar({});
    const toggle = screen.getByRole('button', { name: 'Details' });
    fireEvent.click(toggle);
    const dismissCard = vi.fn();
    const release = claimTopmostEscape(dismissCard);
    try {
      fireEvent.keyDown(toggle, { key: 'Escape' });
      expect(dismissCard).toHaveBeenCalledTimes(1);
      expect(toggle).toHaveAttribute('aria-expanded', 'true');
    } finally {
      release();
    }
    fireEvent.keyDown(toggle, { key: 'Escape' });
    expect(dismissCard).toHaveBeenCalledTimes(1);
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
  });

  it('keeps the mobile glyph visible while only an action outcome is pending', async () => {
    setMobileViewport(true);
    listReminders().mockResolvedValueOnce(overview([reminder()])).mockRejectedValue(new Error('Load failed'));
    renderStateBar({ reminders: { conversationId: 'conv-1', readOnly: false } });
    await waitFor(() => expect(glyph()).toHaveTextContent(WAKE()));
    fireEvent.click(document.querySelector('.statebar-chevron')!);
    fireEvent.click(screen.getByRole('button', { name: 'Cancel reminder' }));
    await screen.findByText('Cancellation saved — list not refreshed');
    fireEvent.click(document.querySelector('.statebar-chevron')!);
    await waitFor(() => expect(glyph()).toHaveTextContent('?'));
  });

});

function setMobileViewport(matches = true) {
  const listeners = new Set<(event: MediaQueryListEvent) => void>();
  Object.defineProperty(window, 'matchMedia', {
    writable: true,
    value: vi.fn().mockImplementation((query: string) => ({
      matches: query === '(max-width: 1024px)' ? matches : false,
      media: query,
      onchange: null,
      addEventListener: vi.fn((_event: string, cb: (event: MediaQueryListEvent) => void) => listeners.add(cb)),
      removeEventListener: vi.fn((_event: string, cb: (event: MediaQueryListEvent) => void) => listeners.delete(cb)),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  });
  return (nextMatches: boolean) => {
    listeners.forEach((listener) => listener({ matches: nextMatches } as MediaQueryListEvent));
  };
}

const pickerModels: ModelInfo[] = [
  { id: 'claude-sonnet-5-5', provider: 'anthropic', description: '', context_window: 1_000_000, recommended: true, effort_capabilities: { support: 'supported', levels: ['low', 'medium', 'high'], native_default: { known: 'high' } }, service_tier_capabilities: 'unsupported' },
  { id: 'gpt-6.2-sol', provider: 'OpenAI', description: 'GPT-6.2 Sol (frontier)', context_window: 272_000, recommended: true, effort_capabilities: { support: 'supported', levels: ['none', 'low', 'medium', 'high', 'xhigh'], native_default: { known: 'medium' } }, service_tier_capabilities: 'supported' },
  { id: 'claude-haiku-5-5', provider: 'anthropic', description: '', context_window: 1_000_000, recommended: false, effort_capabilities: { support: 'unsupported' } },
  { id: 'claude-opus-5-5', provider: 'anthropic', description: '', context_window: 1_000_000, recommended: true, effort_capabilities: { support: 'unknown' } },
];

function makeSelection(overrides: Partial<AssociatedPrStatusEnvelope> = {}): AssociatedPrStatusEnvelope {
  return {
    associated_prs: [
      {
        repo_owner: 'o',
        repo_name: 'r',
        pr_number: 12,
        title: 'Fix CI',
        url: 'https://github.com/scottopell/phoenix-ide/pull/12',
        state: 'OPEN',
        draft: false,
        display_state: 'open',
        base: 'main',
        head: 'task-123-pr-status',
        feedback_status: 'open',
      },
    ],
    active_pr: {
      pr: { repo_owner: 'o', repo_name: 'r', pr_number: 12 },
      provenance: 'inferred',
    },
    ...overrides,
  };
}

function makePrStatusHandle(prStatus: PrStatusResponse, selection: ReturnType<typeof makeSelection> | null = makeSelection()) {
  return {
    state: { status: 'ready' as const, prStatus: selection ? { ...prStatus, selection } : prStatus },
    refresh: vi.fn().mockResolvedValue(undefined),
    refreshForSafety: vi.fn().mockResolvedValue(undefined),
  refreshAfterMutation: vi.fn().mockResolvedValue(undefined),
    activeSelection: selection,
    activePrSummary: selection?.active_pr
      ? selection.associated_prs.find((pr) => pr.repo_owner === selection.active_pr?.pr.repo_owner
        && pr.repo_name === selection.active_pr?.pr.repo_name
        && pr.pr_number === selection.active_pr?.pr.pr_number) ?? null
      : null,
    ambiguous: !!selection && !selection.active_pr && selection.associated_prs.filter((pr) => pr.display_state === 'open' || pr.display_state === 'draft').length > 1,
    pinActivePr: vi.fn().mockResolvedValue(undefined),
    resumeInference: vi.fn().mockResolvedValue(undefined),
  };
}

function mockPrStatus(status: Partial<PrStatusResponse>): PrStatusResponse {
  return {
    found: false,
    refresh: {
      state: 'not_found',
      last_attempted_at: '2026-01-01T00:00:00Z',
      last_refreshed_at: '2026-01-01T00:00:00Z',
      stale: false,
    },
    work_change: { kind: 'clean' },
    ...status,
  };
}

describe('StateBar PR badge', () => {
  it.each([
    [{ display_state: 'merged', check_state: 'passing' }, /#12 merged/i, 'pr-badge--merged'],
    [{ display_state: 'open', check_state: 'passing' }, /#12 checks ✓/i, 'pr-badge--passing'],
    [{ display_state: 'open', check_state: 'pending' }, /#12 checks \.\.\./i, 'pr-badge--pending'],
    [{ display_state: 'draft', check_state: 'pending' }, /#12 draft/i, 'pr-badge--pending'],
    [{ display_state: 'open', check_state: 'failing' }, /#12 checks ✗/i, 'pr-badge--failing'],
    [{ display_state: 'closed', check_state: 'unknown' }, /#12 closed/i, 'pr-badge--failing'],
    [{ display_state: 'open', check_state: 'unknown' }, /^#12$/i, 'pr-badge--unknown'],
  ] as const)('renders %s as %s', async (state, label, className) => {
    renderStateBar({ prStatus: mockPrStatus({
      found: true,
      number: 12,
      title: 'Add PR tracking',
      url: 'https://github.com/scottopell/phoenix-ide/pull/12',
      state: state.display_state.toUpperCase(),
      draft: state.display_state === 'draft',
      base: 'main',
      head: 'task-123-pr-status',
      display_state: state.display_state,
      check_state: state.check_state,
    }) });

    const badge = await screen.findByRole('link', { name: /#12.*Add PR tracking/i });
    expect(badge).toHaveTextContent(label);
    expect(badge).toHaveClass('pr-badge', className);
    expect(badge).toHaveAttribute('href', 'https://github.com/scottopell/phoenix-ide/pull/12');
    expect(badge).toHaveAttribute('target', '_blank');
    expect(badge).toHaveAttribute('rel', 'noreferrer');
    expect(badge.getAttribute('title')).toContain('Add PR tracking');
  });

  it('renders no badge when gh finds no PR', async () => {
    renderStateBar({ prStatus: mockPrStatus({ found: false }) });

    expect(screen.queryByText(/^#\d+/)).not.toBeInTheDocument();
  });

  it('renders a compact gh authentication hint when status is unavailable', async () => {
    renderStateBar({ prStatus: mockPrStatus({ found: false, unavailable_reason: 'not_authenticated' }) });

    expect(screen.getByText('gh auth')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: /^#\d+/ })).not.toBeInTheDocument();
  });

  it('does not fetch PR status itself for conversations without a branch', async () => {
    renderStateBar({ conversation: makeConversation({ branch_name: null, base_branch: null }) });

    await waitFor(() => expect(screen.getAllByText('track-pr-status')).not.toHaveLength(0));
    expect(api.getPrStatus).not.toHaveBeenCalled();
  });

  it('renders PR status as a direct PR link instead of an inline popover trigger', async () => {
    renderStateBar({ prStatus: mockPrStatus({
      found: true,
      number: 12,
      title: 'Fix CI',
      url: 'https://github.com/scottopell/phoenix-ide/pull/12',
      state: 'OPEN',
      draft: false,
      base: 'main',
      head: 'task-123-pr-status',
      display_state: 'open',
      check_state: 'failing',
      check_summary: {
        passing: 1,
        pending: 0,
        failing: 1,
        skipped: 0,
        unknown: 0,
        failing_names: ['test'],
        pending_names: [],
      },
      feedback_summary: { total: 2, unresolved: 2, feedback_status: 'open', items: [], coverage: [] },
    }) });

    const badge = await screen.findByRole('link', { name: /#12 checks ✗/i });
    expect(badge).toHaveClass('pr-badge', 'pr-badge--failing');
    expect(badge).toHaveAttribute('href', 'https://github.com/scottopell/phoenix-ide/pull/12');
    expect(badge).toHaveAttribute('target', '_blank');
    expect(badge).toHaveAttribute('rel', 'noreferrer');
    expect(badge.getAttribute('title')).toContain('Fix CI');
    expect(screen.queryByRole('dialog', { name: /PR CI monitoring/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Auto-fix CI & address comments/i })).not.toBeInTheDocument();
    expect(api.createPrAutoFixContext).not.toHaveBeenCalled();
  });
  it('shows pinned selector choice and can resume automatic inference', async () => {
    const selection = makeSelection({ active_pr: { pr: { repo_owner: 'o', repo_name: 'r', pr_number: 12 }, provenance: 'pinned' } });
    const handle = makePrStatusHandle(mockPrStatus({ found: true, number: 12, url: 'https://github.com/scottopell/phoenix-ide/pull/12', display_state: 'open' }), selection);
    render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation({ conv_mode_label: 'Direct' })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>,
    );

    expect(screen.getByTestId('active-pr-pinned-indicator')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('active-pr-selector-trigger'));
    fireEvent.click(screen.getByTestId('active-pr-resume-inference'));
    await waitFor(() => expect(handle.resumeInference).toHaveBeenCalled());
  });

  it('marks only the fully matching repo/number row as active', async () => {
    const selection = makeSelection({
      associated_prs: [
        { repo_owner: 'o', repo_name: 'r', pr_number: 12, title: 'Main repo PR', url: 'https://github.com/scottopell/phoenix-ide/pull/12', state: 'OPEN', draft: false, display_state: 'open', base: 'main', head: 'a', feedback_status: 'open' },
        { repo_owner: 'fork', repo_name: 'r', pr_number: 12, title: 'Fork PR', url: 'https://github.com/fork/r/pull/12', state: 'OPEN', draft: false, display_state: 'open', base: 'main', head: 'b', feedback_status: 'open' },
      ],
      active_pr: { pr: { repo_owner: 'o', repo_name: 'r', pr_number: 12 }, provenance: 'pinned' },
    });
    const handle = makePrStatusHandle(mockPrStatus({ found: true, number: 12, url: 'https://github.com/scottopell/phoenix-ide/pull/12', display_state: 'open' }), selection);
    render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation({ conv_mode_label: 'Direct' })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByTestId('active-pr-selector-trigger'));
    const dialog = screen.getByRole('dialog', { name: /choose active pull request/i });
    expect(dialog.parentElement).toBe(document.body);
    expect(screen.getByText('Main repo PR').closest('[role="option"]')).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByText('Fork PR').closest('[role="option"]')).toHaveAttribute('aria-selected', 'false');
    expect(screen.getAllByText('Active')).toHaveLength(1);
  });

  it('shows ambiguity explicitly and does not render an unrelated PR badge', async () => {
    const selection = makeSelection({
      associated_prs: [
        { repo_owner: 'o', repo_name: 'r', pr_number: 12, title: 'Fix CI', url: 'https://github.com/scottopell/phoenix-ide/pull/12', state: 'OPEN', draft: false, display_state: 'open', base: 'main', head: 'a', feedback_status: 'open' },
        { repo_owner: 'o', repo_name: 'r', pr_number: 34, title: 'Stacked follow-up', url: 'https://github.com/scottopell/phoenix-ide/pull/34', state: 'OPEN', draft: false, display_state: 'open', base: 'develop', head: 'b', feedback_status: 'open' },
      ],
    });
    delete selection.active_pr;
    const handle = makePrStatusHandle(mockPrStatus({ found: false }), selection);
    render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation({ conv_mode_label: 'Direct' })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>,
    );

    expect(screen.queryByRole('link', { name: /^#12/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId('active-pr-selector-trigger'));
    expect(screen.getByRole('dialog', { name: /choose active pull request/i })).toHaveTextContent('Multiple actionable PRs');
    expect(screen.getByText('b → develop · o/r')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('active-pr-choice-34'));
    await waitFor(() => expect(handle.pinActivePr).toHaveBeenCalledWith({ repo_owner: 'o', repo_name: 'r', pr_number: 34 }));
  });

  it('supports keyboard navigation, selection, escape, and focus restoration', async () => {
    const selection = makeSelection({
      associated_prs: [
        { repo_owner: 'o', repo_name: 'r', pr_number: 12, title: 'Fix CI', url: 'https://github.com/scottopell/phoenix-ide/pull/12', state: 'OPEN', draft: false, display_state: 'open', base: 'main', head: 'task-123-pr-status', feedback_status: 'open' },
        { repo_owner: 'o', repo_name: 'r', pr_number: 34, title: 'Stacked follow-up', url: 'https://github.com/scottopell/phoenix-ide/pull/34', state: 'OPEN', draft: false, display_state: 'open', base: 'task-123-pr-status', head: 'task-123-follow-up', feedback_status: 'open' },
      ],
      latest_observed_branch: { branch_name: 'task-123-follow-up', repository_identity: 'o/r' },
    });
    delete selection.active_pr;
    const handle = makePrStatusHandle(mockPrStatus({ found: false }), selection);
    render(
      <MemoryRouter>
        <button type="button">Before</button>
        <StateBar
          conversation={makeConversation({ conv_mode_label: 'Direct' })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>,
    );

    const trigger = screen.getByTestId('active-pr-selector-trigger');
    fireEvent.click(trigger);
    expect(screen.getByTestId('active-pr-choice-12')).toHaveFocus();
    expect(screen.getByTestId('active-pr-choice-12')).toHaveAttribute('tabindex', '0');
    expect(screen.getByTestId('active-pr-choice-34')).toHaveAttribute('tabindex', '-1');
    fireEvent.keyDown(screen.getByTestId('active-pr-choice-12'), { key: 'ArrowDown' });
    expect(screen.getByTestId('active-pr-choice-34')).toHaveFocus();
    expect(screen.getByTestId('active-pr-choice-12')).toHaveAttribute('tabindex', '-1');
    expect(screen.getByTestId('active-pr-choice-34')).toHaveAttribute('tabindex', '0');
    fireEvent.keyDown(screen.getByTestId('active-pr-choice-34'), { key: 'Home' });
    expect(screen.getByTestId('active-pr-choice-12')).toHaveFocus();
    fireEvent.keyDown(screen.getByTestId('active-pr-choice-12'), { key: 'End' });
    expect(screen.getByTestId('active-pr-choice-34')).toHaveFocus();
    fireEvent.keyDown(screen.getByTestId('active-pr-choice-34'), { key: 'Escape' });
    await waitFor(() => expect(trigger).toHaveFocus());

    fireEvent.click(trigger);
    expect(screen.getByTestId('active-pr-choice-12')).toHaveFocus();
    expect(screen.getByRole('dialog', { name: /choose active pull request/i })).toHaveTextContent('Multiple actionable PRs');
    fireEvent.keyDown(screen.getByTestId('active-pr-choice-12'), { key: 'ArrowDown' });
    fireEvent.click(screen.getByTestId('active-pr-choice-34'));
    await waitFor(() => expect(handle.pinActivePr).toHaveBeenCalledWith({ repo_owner: 'o', repo_name: 'r', pr_number: 34 }));
    await waitFor(() => expect(trigger).toHaveFocus());
  });

  it('clamps the roving PR focus when actionable choices shrink', async () => {
    const firstSelection = makeSelection({
      associated_prs: [
        { repo_owner: 'o', repo_name: 'r', pr_number: 12, title: 'Fix CI', url: 'https://github.com/o/r/pull/12', state: 'OPEN', draft: false, display_state: 'open', base: 'main', head: 'a', feedback_status: 'open' },
        { repo_owner: 'o', repo_name: 'r', pr_number: 34, title: 'Follow-up', url: 'https://github.com/o/r/pull/34', state: 'OPEN', draft: false, display_state: 'open', base: 'main', head: 'b', feedback_status: 'open' },
      ],
    });
    delete firstSelection.active_pr;
    const firstHandle = makePrStatusHandle(mockPrStatus({ found: false }), firstSelection);
    const renderSelector = (handle: ConversationPrStatusHandle) => (
      <MemoryRouter>
        <StateBar
          conversation={makeConversation({ conv_mode_label: 'Direct' })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>
    );
    const { rerender } = render(renderSelector(firstHandle));
    fireEvent.click(screen.getByTestId('active-pr-selector-trigger'));
    fireEvent.keyDown(screen.getByTestId('active-pr-choice-12'), { key: 'End' });
    expect(screen.getByTestId('active-pr-choice-34')).toHaveAttribute('tabindex', '0');

    const shrunkSelection = makeSelection({ associated_prs: [firstSelection.associated_prs[0]!] });
    delete shrunkSelection.active_pr;
    rerender(renderSelector(makePrStatusHandle(mockPrStatus({ found: false }), shrunkSelection)));

    await waitFor(() => expect(screen.getByTestId('active-pr-choice-12')).toHaveAttribute('tabindex', '0'));
    expect(screen.getByTestId('active-pr-choice-12')).toHaveAttribute('data-selection-dialog-autofocus');
  });

  it('does not carry active-PR dialog or pending mutation state across conversations', async () => {
    let resolveFirstPin!: () => void;
    const firstSelection = makeSelection();
    const firstHandle = {
      ...makePrStatusHandle(mockPrStatus({ found: true, number: 12, display_state: 'open' }), firstSelection),
      pinActivePr: vi.fn(() => new Promise<void>((resolve) => { resolveFirstPin = resolve; })),
    };
    const secondSelection = makeSelection({
      associated_prs: [{
        ...makeSelection().associated_prs[0]!,
        pr_number: 34,
        title: 'Conversation B PR',
        url: 'https://github.com/o/r/pull/34',
      }],
      active_pr: { pr: { repo_owner: 'o', repo_name: 'r', pr_number: 34 }, provenance: 'pinned' },
    });
    const secondHandle = makePrStatusHandle(mockPrStatus({ found: true, number: 34, display_state: 'open' }), secondSelection);
    const renderSelector = (conversationId: string, handle: ConversationPrStatusHandle) => (
      <MemoryRouter>
        <StateBar
          conversation={makeConversation({ id: conversationId, conv_mode_label: 'Direct' })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>
    );
    const { rerender } = render(renderSelector('conversation-a', firstHandle));
    fireEvent.click(screen.getByTestId('active-pr-selector-trigger'));
    fireEvent.click(screen.getByTestId('active-pr-choice-12'));
    expect(screen.getByRole('status')).toHaveTextContent('Saving active PR…');

    rerender(renderSelector('conversation-b', secondHandle));

    expect(screen.queryByRole('dialog', { name: /choose active pull request/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId('active-pr-selector-trigger'));
    expect(screen.getByTestId('active-pr-choice-34')).toBeEnabled();

    resolveFirstPin();
    await waitFor(() => expect(screen.getByRole('dialog', { name: /choose active pull request/i })).toBeInTheDocument());
    expect(screen.getByTestId('active-pr-choice-34')).toBeEnabled();
  });

  it('shows pending and visible error state for selector mutations and mobile-safe auto summary', async () => {
    const selection = makeSelection({
      latest_observed_branch: { branch_name: 'task-123-pr-status', repository_identity: 'o/r' },
      active_pr: { pr: { repo_owner: 'o', repo_name: 'r', pr_number: 12 }, provenance: 'pinned' },
    });
    const pinActivePr = vi.fn().mockRejectedValue(new Error('Pin failed'));
    const resumeInference = vi.fn().mockImplementation(() => new Promise<void>(() => {}));
    const handle = { ...makePrStatusHandle(mockPrStatus({ found: true, number: 12, url: 'https://github.com/scottopell/phoenix-ide/pull/12', display_state: 'open' }), selection), pinActivePr, resumeInference };
    render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation({ conv_mode_label: 'Direct' })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByTestId('active-pr-selector-trigger'));
    expect(screen.getByText('Auto follows the latest observed branch: task-123-pr-status · o/r.')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('active-pr-choice-12'));
    expect(await screen.findByRole('alert')).toHaveTextContent('Pin failed');
    fireEvent.click(screen.getByTestId('active-pr-resume-inference'));
    expect(screen.getByRole('status')).toHaveTextContent('Saving active PR…');
  });

  it('defers desktop multi-PR selection to Work Actions only while its rail is available', () => {
    const selection = makeSelection({
      associated_prs: [
        ...makeSelection().associated_prs,
        { repo_owner: 'o', repo_name: 'r', pr_number: 34, title: 'Follow-up', url: 'https://github.com/o/r/pull/34', state: 'OPEN', draft: false, display_state: 'open', base: 'task-123-pr-status', head: 'follow-up', feedback_status: 'open' },
      ],
    });
    const handle = makePrStatusHandle(mockPrStatus({ found: true, number: 12, display_state: 'open' }), selection);
    const props = {
      conversation: makeConversation(),
      connectionState: 'connected' as const,
      connectionAttempt: 0,
      nextRetryIn: null,
      contextWindowUsed: 0,
      modelContextWindow: 200_000,
      prStatusHandle: handle,
    };
    const { rerender } = render(
      <MemoryRouter>
        <StateBar {...props} convState={{ type: 'idle' }} />
      </MemoryRouter>,
    );

    expect(screen.queryByTestId('active-pr-selector-trigger')).not.toBeInTheDocument();

    rerender(
      <MemoryRouter>
        <StateBar
          {...props}
          convState={{
            type: 'recoverable_continuation_failure',
            message: 'Selected model is at capacity',
            error_kind: 'server_overloaded',
            operation_id: 'continuation-operation-1',
            attempt: 1,
          }}
        />
      </MemoryRouter>,
    );
    expect(screen.queryByTestId('active-pr-selector-trigger')).not.toBeInTheDocument();

    rerender(
      <MemoryRouter>
        <StateBar {...props} convState={{ type: 'llm_requesting', attempt: 1 }} />
      </MemoryRouter>,
    );
    expect(screen.getByTestId('active-pr-selector-trigger')).toBeInTheDocument();
  });

  it('keeps the selector when Work Actions is unavailable for an archived conversation', () => {
    const selection = makeSelection({
      associated_prs: [
        ...makeSelection().associated_prs,
        { repo_owner: 'o', repo_name: 'r', pr_number: 34, title: 'Follow-up', url: 'https://github.com/o/r/pull/34', state: 'OPEN', draft: false, display_state: 'open', base: 'task-123-pr-status', head: 'follow-up', feedback_status: 'open' },
      ],
    });
    const handle = makePrStatusHandle(mockPrStatus({ found: true, number: 12, display_state: 'open' }), selection);
    render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation({ archived: true })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          workActionsAvailable={false}
          prStatusHandle={handle}
        />
      </MemoryRouter>,
    );

    expect(screen.getByTestId('active-pr-selector-trigger')).toBeInTheDocument();
  });

  it('keeps the selector when an explicit active PR is missing from associated summaries', () => {
    const selection = makeSelection({
      associated_prs: [
        ...makeSelection().associated_prs,
        { repo_owner: 'o', repo_name: 'r', pr_number: 34, title: 'Follow-up', url: 'https://github.com/o/r/pull/34', state: 'OPEN', draft: false, display_state: 'open', base: 'task-123-pr-status', head: 'follow-up', feedback_status: 'open' },
      ],
      active_pr: { pr: { repo_owner: 'o', repo_name: 'r', pr_number: 99 }, provenance: 'pinned' },
    });
    const handle = makePrStatusHandle(mockPrStatus({ found: false }), selection);
    render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>,
    );

    expect(handle.activePrSummary).toBeNull();
    expect(screen.getByTestId('active-pr-selector-trigger')).toBeInTheDocument();
  });

  it('keeps the selector when a terminal active PR cannot be represented by the desktop rail', () => {
    const openPr = makeSelection().associated_prs[0]!;
    const terminalPr = { ...openPr, pr_number: 34, title: 'Merged PR', display_state: 'merged' as const, state: 'CLOSED', url: 'https://github.com/o/r/pull/34' };
    const selection = makeSelection({
      associated_prs: [openPr, terminalPr],
      active_pr: { pr: { repo_owner: 'o', repo_name: 'r', pr_number: 34 }, provenance: 'pinned' },
    });
    const handle = makePrStatusHandle(mockPrStatus({ found: true, number: 34, display_state: 'merged' }), selection);
    render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          prStatusHandle={handle}
        />
      </MemoryRouter>,
    );

    expect(screen.getByTestId('active-pr-selector-trigger')).toBeInTheDocument();
  });
});

describe('StateBar model picker enablement (task 02713)', () => {
  const models: ModelInfo[] = [
    { id: 'claude-sonnet-5-5', provider: 'anthropic', description: '', context_window: 1_000_000, recommended: true },
    { id: 'claude-haiku-5-5', provider: 'anthropic', description: '', context_window: 1_000_000, recommended: false },
    { id: 'claude-opus-5-5', provider: 'anthropic', description: '', context_window: 1_000_000, recommended: true },
  ];

  function openDetails() {
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
  }

  function renderWithState(convState: ConversationState) {
    return render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={convState}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          availableModels={models}
          onUpgradeModel={vi.fn()}
        />
      </MemoryRouter>,
    );
  }

  it('renders the model picker as an interactive button in error state', () => {
    const { container } = renderWithState({ type: 'error', message: 'overloaded', error_kind: 'server_overloaded' });
    openDetails();
    expect(container.querySelector('button.conv-model--button')).not.toBeNull();
  });

  it('renders the model picker as an interactive button when idle', () => {
    const { container } = renderWithState({ type: 'idle' });
    openDetails();
    expect(container.querySelector('button.conv-model--button')).not.toBeNull();
  });

  it('disables the model picker (read-only span) while an LLM request is in flight', () => {
    const { container } = renderWithState({ type: 'llm_requesting', attempt: 1 });
    openDetails();
    expect(container.querySelector('button.conv-model--button')).toBeNull();
    expect(container.querySelector('span.conv-model')).not.toBeNull();
  });

  it('explains the mobile model lock while an operation is in flight', () => {
    setMobileViewport(true);
    renderWithState({ type: 'llm_requesting', attempt: 1 });
    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    expect(screen.getByText(/locked until the current operation settles/i)).toBeInTheDocument();
    expect(screen.queryByRole('dialog', { name: /model, effort, and speed/i })).not.toBeInTheDocument();
  });

  it('keeps Fast status visible while the mobile configuration is locked', () => {
    setMobileViewport(true);
    renderStateBar({
      conversation: makeConversation({ model: 'gpt-6.2-sol', service_tier: 'fast' }),
      convState: { type: 'llm_requesting', attempt: 1 },
      availableModels: pickerModels,
      onUpgradeModel: vi.fn(),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    expect(screen.getByText(/gpt-6.2-sol/i).closest('.conv-model')).toHaveTextContent('Fast');
    expect(screen.getByText(/locked until the current operation settles/i)).toBeInTheDocument();
  });

  it('does not show active-operation guidance in terminal states', () => {
    setMobileViewport(true);
    renderStateBar({
      convState: { type: 'terminal' },
      availableModels: pickerModels,
      onUpgradeModel: vi.fn(),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    expect(screen.queryByText(/locked until the current operation settles/i)).not.toBeInTheDocument();
  });

  it('explains response-gated model locks without implying background work', () => {
    setMobileViewport(true);
    renderStateBar({
      convState: { type: 'awaiting_user_response', questions: [] },
      availableModels: pickerModels,
      onUpgradeModel: vi.fn(),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    expect(screen.getByText(/awaits your response or approval/i)).toBeInTheDocument();
    expect(screen.queryByText(/operation settles/i)).not.toBeInTheDocument();
  });

  it('discards staged model edits if the conversation starts work', () => {
    setMobileViewport(true);
    const onUpgradeModel = vi.fn();
    const { rerender } = renderWithState({ type: 'idle' });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    fireEvent.click(screen.getByTitle(/Model: claude-sonnet-5-5/i));
    fireEvent.click(screen.getByRole('radio', { name: /claude-opus-5-5/i }));

    rerender(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'llm_requesting', attempt: 1 }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          availableModels={models}
          onUpgradeModel={onUpgradeModel}
        />
      </MemoryRouter>,
    );
    expect(screen.queryByRole('dialog', { name: /model, effort, and speed/i })).not.toBeInTheDocument();

    rerender(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          availableModels={models}
          onUpgradeModel={onUpgradeModel}
        />
      </MemoryRouter>,
    );
    expect(screen.queryByRole('dialog', { name: /model, effort, and speed/i })).not.toBeInTheDocument();
    expect(onUpgradeModel).not.toHaveBeenCalled();
  });

  it('disables the model picker while a tool is executing', () => {
    const { container } = renderWithState({
      type: 'tool_executing',
      current_tool: { id: 't', name: 'bash', input: {} },
      remaining_tools: [],
    });
    openDetails();
    expect(container.querySelector('span.conv-model')).not.toBeNull();
    expect(container.querySelector('button.conv-model--button')).toBeNull();
  });
});

describe('StateBar manual continuation action', () => {
  it('offers manual continuation below the warning threshold while idle', async () => {
    const onTriggerContinuation = vi.fn();
    renderStateBar({
      contextWindowUsed: 100_000,
      modelContextWindow: 1_000_000,
      continuation: { phase: 'idle', onTrigger: onTriggerContinuation },
    });

    fireEvent.click(screen.getByText('100k / 1M'));

    const action = await screen.findByRole('button', { name: /summarize & continue/i });
    expect(screen.getByText(/continue in a new conversation/i)).toBeInTheDocument();

    fireEvent.click(action);

    expect(onTriggerContinuation).toHaveBeenCalledTimes(1);
  });

  it('does not offer manual continuation while the conversation is busy', () => {
    renderStateBar({
      convState: { type: 'awaiting_llm' },
      contextWindowUsed: 100_000,
      modelContextWindow: 1_000_000,
      continuation: { phase: 'unavailable' },
    });

    fireEvent.click(screen.getByText('100k / 1M'));

    expect(screen.queryByRole('button', { name: /summarize & continue/i })).not.toBeInTheDocument();
  });
});

// Working-phase indicators (REQ-WPV-001 / 003 / 004 / 005). The reducer
// math driving these is unit-tested above; these tests pin the StateBar's
// composition function — which combinations of (connectionState, convState,
// phaseStateUpdatedAt, lastSseEventAt) produce which text + dot class.
describe('StateBar status line priorities', () => {
  const NOW = Date.parse('2030-01-01T12:00:00Z');
  const wake: Reminder = {
    id: 'rem-1', product_conversation_id: 'product-1', text: 'Check the deploy',
    due_at_us: Date.parse('2030-01-01T19:30:00Z') * 1000, timezone: 'UTC',
    revision: 1, created_at_us: 1, state: { kind: 'scheduled' },
  };
  const working = {
    convState: { type: 'llm_requesting', attempt: 1 } as const,
    phaseStateUpdatedAt: NOW - 12_000,
    contextWindowUsed: 48_000,
    reminders: { conversationId: 'conv-1', readOnly: false },
    availableModels: pickerModels,
    onUpgradeModel: vi.fn(),
  };
  const toggle = () => screen.getByRole('button', { name: /^Details/ });
  const modelControl = () => document.querySelector('.conv-model');

  beforeEach(() => {
    vi.spyOn(Date, 'now').mockReturnValue(NOW);
    (api.listReminders as ReturnType<typeof vi.fn>).mockResolvedValue(overview([wake]));
  });
  afterEach(() => { vi.mocked(Date.now).mockRestore(); });

  it('puts state, context, next wake and PR identity on the desktop primary lines, model behind details', async () => {
    renderStateBar({
      ...working,
      prStatus: mockPrStatus({
        found: true, number: 12, title: 'Fix CI', url: 'https://github.com/o/r/pull/12',
        state: 'OPEN', display_state: 'open', check_state: 'passing',
        selection: makeSelection(),
      }),
    });
    const right = document.querySelector<HTMLElement>('#state-bar-right')!;
    const wakeItem = await within(right).findByRole('button', { name: /next wake/ });
    const state = right.querySelector('#state-text')!;
    const context = within(right).getByText('48k / 200k');
    expect(state).toHaveTextContent('awaiting LLM response 12s');
    expect(state.querySelector('.state-text__elapsed')).toHaveTextContent(/^12s$/);
    expect(state.compareDocumentPosition(context) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(context.compareDocumentPosition(wakeItem) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    const left = document.querySelector<HTMLElement>('#state-bar-left')!;
    expect(within(left).getByRole('link', { name: /#12 checks ✓/ })).toBeVisible();
    expect(left.querySelector('.active-pr-selector-trigger')).toBeVisible();

    expect(modelControl()).toBeNull();
    fireEvent.click(toggle());
    expect(modelControl()).toBeVisible();
    expect(left).not.toContainElement(modelControl() as HTMLElement);
    expect(right).not.toContainElement(modelControl() as HTMLElement);
    expect(screen.getByText(/locked until the current operation settles/)).toBeVisible();
  });

  it('keeps state, context readout and reminder glyph on the collapsed row and expands when the readout is tapped', async () => {
    setMobileViewport(true);
    renderStateBar(working);
    const row = document.querySelector<HTMLElement>('.statebar-mobile-primary')!;
    await waitFor(() => expect(row.querySelector('.statebar-reminder--glyph')).toBeVisible());
    expect(row.querySelector('.state-text__elapsed')).toHaveTextContent(/^12s$/);
    const readout = row.querySelector<HTMLElement>('.context-readout')!;
    expect(readout).toHaveTextContent('24%');
    expect(row.querySelector('.context-indicator')).toBeNull();

    fireEvent.click(readout);

    expect(document.querySelector('#state-bar')).toHaveClass('statebar-mobile-expanded');
    expect(document.querySelector('.context-menu')).toBeNull();
    expect(api.getConversationUsage).not.toHaveBeenCalled();
    expect(document.querySelector('.statebar-mobile-section--runtime .context-indicator')).toBeVisible();
  });

  it('uses an icon for Ember’s wake and opens Files from the compact drawer', async () => {
    setMobileViewport(true);
    const onOpenFiles = vi.fn();
    renderStateBar({
      ...working,
      onOpenFiles,
      conversationExtension: { summary: <span>Watching 3</span>, details: <div>Extension details</div> },
    });
    const summary = `next wake ${formatReminderWakeTime(wake, NOW)}`;
    const icon = await screen.findByTitle(summary);
    expect(icon).toHaveAccessibleName(summary);
    expect(icon.textContent).toBe('');
    expect(icon.querySelector('svg')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Browse project files' })).not.toBeInTheDocument();

    fireEvent.click(icon);

    expect(within(screen.getByRole('region', { name: 'Reminders' })).getByText(summary)).toBeVisible();
    const files = screen.getByRole('button', { name: 'Browse project files' });
    expect(files).toBeVisible();
    expect(files.closest('.statebar-mobile-details')).not.toBeNull();
    fireEvent.click(files);
    expect(onOpenFiles).toHaveBeenCalledOnce();
  });

  it('uses one Coordinator details control that absorbs the summary and the model control', () => {
    renderStateBar({
      ...working,
      conversationExtension: { summary: <span>Watching 3 Running 1 Auto On</span>, details: <div>Extension details</div> },
    });
    expect(document.querySelectorAll('.statebar-conversation-extension-toggle')).toHaveLength(1);
    expect(screen.getByText('Watching 3 Running 1 Auto On')).not.toBeVisible();
    // Extension details stay mounted while closed: they own the summary's polling.
    expect(screen.getByText('Extension details')).not.toBeVisible();
    fireEvent.click(toggle());
    expect(screen.getByText('Watching 3 Running 1 Auto On')).toBeVisible();
    expect(screen.getByText('Extension details')).toBeVisible();
    expect(modelControl()).toBeVisible();
    fireEvent.pointerDown(document.body);
    expect(screen.getByText('Extension details')).toBeVisible();
  });

  it('opens desktop details when the extension requires attention', () => {
    renderStateBar({
      ...working,
      conversationExtension: { summary: <span>Auto On · Failed</span>, details: <div>Retry</div>, attention: 'admission-failed:row' },
    });
    expect(screen.getByText('Retry')).toBeVisible();
    expect(toggle()).toHaveAttribute('aria-expanded', 'true');
    expect(toggle()).toHaveAccessibleName(/needs attention/);
  });

  it.each([
    ['desktop', false, '.statebar-conversation-extension-toggle'],
    ['phone', true, '.statebar-chevron'],
  ])('reopens on %s each time the same attention value returns after clearing', (_, phone, control) => {
    if (phone) setMobileViewport(true);
    const bar = (attention: string | null) => (
      <MemoryRouter>
        <StateBar conversation={makeConversation()} convState={{ type: 'idle' }} connectionState="connected" connectionAttempt={0}
          nextRetryIn={null} contextWindowUsed={0} modelContextWindow={200_000}
          conversationExtension={{ summary: <span>Auto</span>, details: <div>Retry</div>, attention }} />
      </MemoryRouter>
    );
    const { rerender } = render(bar('load-failed'));
    const disclosure = () => document.querySelector<HTMLButtonElement>(control)!;
    for (let flap = 0; flap < 2; flap += 1) {
      expect(disclosure()).toHaveAttribute('aria-expanded', 'true');
      fireEvent.click(disclosure());
      rerender(bar('load-failed'));
      expect(disclosure()).toHaveAttribute('aria-expanded', 'false');
      rerender(bar(null));
      expect(disclosure()).toHaveAttribute('aria-expanded', 'false');
      rerender(bar('load-failed'));
    }
    expect(disclosure()).toHaveAttribute('aria-expanded', 'true');
  });

  it('keeps the ordinary details popover above a tall composer', () => {
    const composer = document.createElement('div');
    composer.id = 'input-area';
    composer.getBoundingClientRect = () => new DOMRect(0, 0, 800, 240);
    document.body.appendChild(composer);
    try {
      renderStateBar(working);
      fireEvent.click(toggle());
      expect(document.querySelector('#statebar-conversation-extension-details')).toHaveStyle({ bottom: 'calc(100% + 256px)' });
    } finally {
      composer.remove();
    }
  });

  it('closes ordinary details on an outside press and on Escape, returning focus to the toggle', () => {
    renderStateBar({ ...working, convState: { type: 'idle' } });
    fireEvent.click(toggle());
    fireEvent.pointerDown(document.body);
    expect(modelControl()).toBeNull();

    fireEvent.click(toggle());
    fireEvent.keyDown(modelControl()!, { key: 'Escape' });
    expect(modelControl()).toBeNull();
    expect(toggle()).toHaveFocus();
  });

  describe('Escape with the real global shortcut', () => {
    const extension = { summary: <span>Watching 3</span>, details: <div>Extension details</div> };
    const path = () => screen.getByTestId('path').textContent;
    function Path() { return <output data-testid="path">{useLocation().pathname}</output>; }
    function Shortcuts() { useGlobalKeyboardShortcuts(); return null; }
    const bar = (props: Partial<ComponentProps<typeof StateBar>>) => (
      <StateBar conversation={makeConversation()} connectionState="connected" connectionAttempt={0} nextRetryIn={null}
        modelContextWindow={200_000} {...working} convState={{ type: 'idle' }} {...props} />
    );
    const renderApp = (props: Partial<ComponentProps<typeof StateBar>> = {}) => render(
      <FocusScopeProvider><MemoryRouter initialEntries={['/product-conversations/p1']}>
        <Shortcuts /><Path /><input aria-label="composer" />{bar(props)}
      </MemoryRouter></FocusScopeProvider>,
    );
    const blur = () => act(() => { (document.activeElement as HTMLElement | null)?.blur(); });

    it.each([
      ['ordinary', {}],
      ['Coordinator', { conversationExtension: extension }],
    ])('closes %s details and keeps the route with focus on body', (_, props) => {
      renderApp(props);
      fireEvent.click(toggle());
      blur();
      expect(document.body).toHaveFocus();
      fireEvent.keyDown(document.body, { key: 'Escape' });
      expect(toggle()).toHaveAttribute('aria-expanded', 'false');
      expect(path()).toBe('/product-conversations/p1');
      expect(toggle()).toHaveFocus();
      blur();
      fireEvent.keyDown(document.body, { key: 'Escape' });
      expect(path()).toBe('/');
    });

    it.each([
      ['the Model label', {}, () => screen.getByText('Model')],
      ['the lock reason', { convState: working.convState }, () => screen.getByText(/locked until the current operation settles/)],
    ])('closes and keeps the route after pressing %s', (_, props, target) => {
      renderApp(props);
      fireEvent.click(toggle());
      fireEvent.pointerDown(target());
      fireEvent.click(target());
      blur();
      fireEvent.keyDown(document.body, { key: 'Escape' });
      expect(toggle()).toHaveAttribute('aria-expanded', 'false');
      expect(path()).toBe('/product-conversations/p1');
    });

    it('keeps the route when Escape is pressed on the toggle', () => {
      renderApp();
      fireEvent.click(toggle());
      act(() => { toggle().focus(); });
      fireEvent.keyDown(toggle(), { key: 'Escape' });
      expect(toggle()).toHaveAttribute('aria-expanded', 'false');
      expect(path()).toBe('/product-conversations/p1');
    });

    it('closes ordinary details from the composer without taking its focus', () => {
      renderApp();
      fireEvent.click(toggle());
      const composer = screen.getByLabelText('composer');
      act(() => { composer.focus(); });
      fireEvent.keyDown(composer, { key: 'Escape' });
      expect(toggle()).toHaveAttribute('aria-expanded', 'false');
      expect(composer).toHaveFocus();
      expect(path()).toBe('/product-conversations/p1');
    });

    it('leaves Coordinator details open when Escape belongs to the composer', () => {
      renderApp({ conversationExtension: extension });
      fireEvent.click(toggle());
      const composer = screen.getByLabelText('composer');
      act(() => { composer.focus(); });
      fireEvent.keyDown(composer, { key: 'Escape' });
      expect(toggle()).toHaveAttribute('aria-expanded', 'true');
    });

    it('gives Escape inside the reminder popover to that popover', async () => {
      renderApp({ conversationExtension: extension });
      const item = await screen.findByRole('button', { name: /next wake/ });
      fireEvent.click(toggle());
      fireEvent.click(item);
      const dialog = screen.getByRole('dialog', { name: 'Reminders' });
      await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
      fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
      expect(item).toHaveAttribute('aria-expanded', 'false');
      expect(toggle()).toHaveAttribute('aria-expanded', 'true');
    });

    it('leaves Escape to an open model dialog', () => {
      renderApp();
      fireEvent.click(toggle());
      fireEvent.click(modelControl()!);
      fireEvent.keyDown(screen.getByRole('dialog', { name: /model, effort, and speed/i }), { key: 'Escape' });
      expect(toggle()).toHaveAttribute('aria-expanded', 'true');
      expect(path()).toBe('/product-conversations/p1');
    });

    // happy-dom does not match `dialog:modal`, so only details are asserted here.
    it('does not close details behind an open model dialog', () => {
      renderApp();
      fireEvent.click(toggle());
      fireEvent.click(modelControl()!);
      fireEvent.keyDown(document.body, { key: 'Escape' });
      expect(toggle()).toHaveAttribute('aria-expanded', 'true');
    });

    it('ignores Escape while composing text', () => {
      renderApp();
      fireEvent.click(toggle());
      fireEvent.keyDown(screen.getByLabelText('composer'), { key: 'Escape', isComposing: true });
      expect(toggle()).toHaveAttribute('aria-expanded', 'true');
    });
  });

  it.each([
    ['closes ordinary details', undefined, 'false'],
    ['keeps Coordinator details open', { summary: <span>Watching 3</span>, details: <div>Extension details</div> }, 'true'],
  ])('%s when the conversation changes', (_, conversationExtension, expanded) => {
    const view = (id: string) => (
      <MemoryRouter><StateBar conversation={makeConversation({ id })} convState={{ type: 'idle' }} connectionState="connected" connectionAttempt={0}
        nextRetryIn={null} contextWindowUsed={0} modelContextWindow={200_000} conversationExtension={conversationExtension} /></MemoryRouter>
    );
    const { rerender } = render(view('conv-1'));
    fireEvent.click(toggle());
    expect(toggle()).toHaveAttribute('aria-expanded', 'true');
    rerender(view('conv-2'));
    expect(toggle()).toHaveAttribute('aria-expanded', expanded);
  });

  it('shows the context readout only on the collapsed row', () => {
    setMobileViewport(true);
    renderStateBar({ ...working, convState: { type: 'idle' } });
    const row = document.querySelector<HTMLElement>('.statebar-mobile-primary')!;
    const chevron = document.querySelector('.statebar-chevron')!;
    expect(row.querySelector('.context-readout')).toBeVisible();
    fireEvent.click(chevron);
    expect(document.querySelector('.context-readout')).toBeNull();
    expect(document.querySelectorAll('.context-indicator')).toHaveLength(1);
    fireEvent.click(chevron);
    expect(row.querySelector('.context-readout')).toBeVisible();
  });

  it('keeps details open under the model dialog and restores focus to the model control', async () => {
    renderStateBar({ ...working, convState: { type: 'idle' } });
    fireEvent.click(toggle());
    fireEvent.click(modelControl()!);
    const dialog = screen.getByRole('dialog', { name: /model, effort, and speed/i });
    fireEvent.pointerDown(dialog);
    expect(modelControl()).not.toBeNull();
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => expect(modelControl()).toHaveFocus());
  });

  it('restores focus to the details toggle when the model control is gone', async () => {
    const props = { conversation: makeConversation(), connectionState: 'connected' as const, connectionAttempt: 0, nextRetryIn: null, contextWindowUsed: 0, modelContextWindow: 200_000, availableModels: pickerModels, onUpgradeModel: vi.fn() };
    const view = (convState: ConversationState) => <MemoryRouter><StateBar {...props} convState={convState} /></MemoryRouter>;
    const { rerender } = render(view({ type: 'idle' }));
    fireEvent.click(toggle());
    fireEvent.click(modelControl()!);
    rerender(view({ type: 'llm_requesting', attempt: 1 }));
    await waitFor(() => expect(toggle()).toHaveFocus());
  });
});

const statusText = () => document.querySelector('.state-text')?.textContent ?? '';

describe('StateBar working-phase indicators', () => {
  const T_NOW = 1_700_000_000_000; // any stable wall-clock anchor

  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(T_NOW);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('renders the live elapsed counter for llm_requesting (REQ-WPV-001/003)', () => {
    // 7 seconds into the llm_requesting phase.
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 1 },
      phaseStateUpdatedAt: T_NOW - 7_000,
      lastSseEventAt: T_NOW - 1_000,
    });
    expect(statusText()).toMatch(/awaiting LLM response.*7s/i);
    const dot = document.querySelector('.dot');
    expect(dot?.className).toMatch(/working/);
  });

  // Retry-suffix composition (REQ-WPV-003 / REQ-LRV-001). The
  // `turnRetryContext` is populated by `sse_llm_attempt` and survives
  // intra-turn phase transitions, so the suffix appears on every
  // working-phase rendering until agent_done / error clears it.
  it('appends "(retry K/N after <reason>)" during llm_requesting pre-first-byte', () => {
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 2 },
      phaseStateUpdatedAt: T_NOW - 5_000,
      lastSseEventAt: T_NOW - 1_000,
      turnRetryContext: { attempt: 2, maxAttempts: 3, reasonText: 'rate limit' },
    });
    expect(statusText()).toMatch(/awaiting LLM response.*5s.*\(retry 2\/3 after rate limit\)/i);
  });

  it('appends the retry suffix even when first byte has arrived ("streaming (retry…)")', () => {
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 3 },
      phaseStateUpdatedAt: T_NOW - 2_000,
      lastSseEventAt: T_NOW - 200,
      firstByteRequestId: 'req-xyz',
      turnRetryContext: { attempt: 3, maxAttempts: 3, reasonText: 'server error' },
    });
    expect(statusText()).toMatch(/^streaming \(retry 3\/3 after server error\)$/i);
  });

  it('shows streaming for an in-flight overload retry after first byte', () => {
    renderStateBar({
      convState: { type: 'server_overload_retrying', target: 'ordinary', attempt: 3, maxAttempts: 5, retryAt: null },
      phaseStateUpdatedAt: T_NOW - 2_000,
      lastSseEventAt: T_NOW - 200,
      firstByteRequestId: 'overload-req-3',
      turnRetryContext: { attempt: 3, maxAttempts: 5, reasonText: 'server overloaded' },
    });
    expect(statusText()).toMatch(/^streaming \(retry 3\/5 after server overloaded\)$/i);
    expect(statusText()).not.toMatch(/model overloaded/i);
  });

  it('appends the retry suffix on tool_executing too (carries across intra-turn transitions)', () => {
    renderStateBar({
      convState: {
        type: 'tool_executing',
        current_tool: { id: 'bash-1', name: 'bash', input: {} },
        remaining_tools: [],
      },
      phaseStateUpdatedAt: T_NOW - 12_000,
      lastSseEventAt: T_NOW - 1_000,
      turnRetryContext: { attempt: 2, maxAttempts: 3, reasonText: 'network error' },
    });
    expect(statusText()).toMatch(/\b12s.*\(retry 2\/3 after network error\)/i);
  });

  it('omits the retry suffix when turnRetryContext is null', () => {
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 1 },
      phaseStateUpdatedAt: T_NOW - 4_000,
      lastSseEventAt: T_NOW - 1_000,
      turnRetryContext: null,
    });
    expect(statusText()).not.toMatch(/\(retry/i);
  });

  it('renders the live counter for non-llm working phases too (REQ-WPV-001)', () => {
    // tool_executing is the same generalized path now.
    renderStateBar({
      convState: {
        type: 'tool_executing',
        current_tool: { id: 'bash-1', name: 'bash', input: {} },
        remaining_tools: [],
      },
      phaseStateUpdatedAt: T_NOW - 12_000,
      lastSseEventAt: T_NOW - 1_000,
    });
    // The state-description helper produces "running bash" or similar;
    // we just assert the elapsed suffix is present.
    expect(statusText()).toMatch(/\b12s\b/);
  });

  it('overrides working text with "no signal from server" when watchdog stale (REQ-WPV-004)', () => {
    vi.useFakeTimers();
    // 40s since the last observed SSE event > 35s threshold.
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 1 },
      phaseStateUpdatedAt: T_NOW - 50_000,
      lastSseEventAt: T_NOW - 40_000,
    });
    expect(statusText()).toMatch(/no signal from server for 40s/i);
    const dot = document.querySelector('.dot');
    expect(dot?.className).toMatch(/degraded/);
  });

  it('prioritizes Global watchdog degradation and clears it after a fresh event', () => {
    vi.useFakeTimers();
    setMobileViewport(true);
    const lastEventRef = { current: T_NOW };
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 1 },
      phaseStateUpdatedAt: T_NOW,
      lastSseEventAtRef: lastEventRef,
      conversationExtension: {
        summary: <span>Watching 3</span>,
        details: <div>Global activity details</div>,
      },
    });

    expect(document.querySelector('.statebar-mobile-status .state-text')).toHaveTextContent('model wait');
    act(() => vi.advanceTimersByTime(36_000));
    const degraded = document.querySelector('.statebar-mobile-status .state-text');
    expect(degraded).toBeVisible();
    expect(degraded).toHaveTextContent(/no signal 36s/i);
    expect(degraded!.querySelector('.state-text__elapsed')).toBeVisible();
    expect(document.querySelector('.statebar-mobile-status .dot')).toHaveClass('degraded');

    lastEventRef.current = Date.now();
    act(() => vi.advanceTimersByTime(1_000));
    expect(document.querySelector('.statebar-mobile-status .state-text')).toHaveTextContent('model wait');
    expect(statusText()).not.toMatch(/no signal from server/i);
  });

  it('does NOT trip the watchdog when not in a working phase', () => {
    // Even after a long silence, idle conversations are not "stuck."
    renderStateBar({
      convState: { type: 'idle' },
      phaseStateUpdatedAt: T_NOW - 60_000,
      lastSseEventAt: T_NOW - 60_000,
    });
    expect(statusText()).not.toMatch(/no signal from server/i);
    expect(statusText()).toMatch(/ready/i);
  });

  it('does NOT trip the watchdog when the connection has already degraded', () => {
    // Reconnecting / offline carry their own messaging; the watchdog
    // should disarm to avoid duplicate "no signal" + "reconnecting" text.
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 1 },
      connectionState: 'reconnecting',
      connectionAttempt: 2,
      phaseStateUpdatedAt: T_NOW - 10_000,
      lastSseEventAt: T_NOW - 60_000, // > 35s but connection isn't healthy
    });
    expect(statusText()).not.toMatch(/no signal from server/i);
  });

  it('shows BOTH connection + last-known activity during reconnecting (REQ-WPV-005)', () => {
    // The capture happens on the connected→reconnecting transition;
    // a single render starting in reconnecting won't have the snapshot,
    // so this test re-renders the component to simulate the edge.
    const { rerender } = render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'llm_requesting', attempt: 1 }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          phaseStateUpdatedAt={T_NOW - 12_000}
          lastSseEventAtRef={{ current: T_NOW - 1_000 }}
        />
      </MemoryRouter>,
    );
    // First render — connected, working: shows "awaiting LLM response ... 12s".
    expect(statusText()).toMatch(/awaiting LLM response.*12s/i);
    // Connection drops mid-working — capture snapshot, freeze elapsed.
    rerender(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'llm_requesting', attempt: 1 }}
          connectionState="reconnecting"
          connectionAttempt={2}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          phaseStateUpdatedAt={T_NOW - 12_000}
          lastSseEventAtRef={{ current: T_NOW - 1_000 }}
        />
      </MemoryRouter>,
    );
    // Now we should see "reconnecting (2) — last: awaiting LLM response ... 12s".
    expect(statusText()).toMatch(/reconnecting \(2\).*last.*awaiting LLM response.*12s/i);
    const dot = document.querySelector('.dot');
    expect(dot?.className).toMatch(/reconnecting/);
  });

  it('freezes overload in-flight streaming in the disconnected activity snapshot', () => {
    const props = {
      conversation: makeConversation(),
      convState: { type: 'server_overload_retrying', target: 'ordinary', attempt: 2, maxAttempts: 5, retryAt: null } as ConversationState,
      connectionAttempt: 0,
      nextRetryIn: null,
      contextWindowUsed: 0,
      modelContextWindow: 200_000,
      phaseStateUpdatedAt: T_NOW - 5_000,
      lastSseEventAtRef: { current: T_NOW - 100 },
      firstByteRequestId: 'overload-req-2',
    };
    const { rerender } = render(
      <MemoryRouter><StateBar {...props} connectionState="connected" /></MemoryRouter>,
    );
    expect(statusText()).toMatch(/^streaming \(retry 2\/5 after model overloaded\)$/i);

    rerender(
      <MemoryRouter>
        <StateBar {...props} connectionState="reconnecting" connectionAttempt={2} />
      </MemoryRouter>,
    );
    rerender(
      <MemoryRouter>
        <StateBar {...props} connectionState="reconnecting" connectionAttempt={3} />
      </MemoryRouter>,
    );
    expect(statusText()).toMatch(/reconnecting \(3\).*last: streaming/i);
    expect(statusText()).not.toMatch(/last: model overloaded/i);
  });

  it('renders and decrements the persisted overload countdown after reconnect (REQ-LRV-008)', () => {
    const retryAt = T_NOW + 10_000;
    const { rerender } = renderStateBar({
      convState: { type: 'server_overload_retrying', target: 'ordinary', attempt: 2, maxAttempts: 5, retryAt },
      phaseStateUpdatedAt: T_NOW,
      lastSseEventAt: T_NOW,
      turnRetryContext: { attempt: 2, maxAttempts: 5, reasonText: 'server overloaded' },
    });
    expect(statusText()).toMatch(/model overloaded — retrying in 10s.*retry 2\/5/i);

    act(() => vi.advanceTimersByTime(3_000));
    expect(statusText()).toMatch(/model overloaded — retrying in 7s.*retry 2\/5/i);

    rerender(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'server_overload_retrying', target: 'ordinary', attempt: 2, maxAttempts: 5, retryAt }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          phaseStateUpdatedAt={T_NOW}
          lastSseEventAtRef={{ current: T_NOW + 3_000 }}
          turnRetryContext={{ attempt: 2, maxAttempts: 5, reasonText: 'server overloaded' }}
        />
      </MemoryRouter>,
    );
    expect(statusText()).toMatch(/model overloaded — retrying in 7s.*retry 2\/5/i);
  });

  it('renders persisted overload attempt bounds before retry context is reconstructed', () => {
    renderStateBar({
      convState: { type: 'server_overload_retrying', target: 'ordinary', attempt: 4, maxAttempts: 5, retryAt: T_NOW + 8_000 },
      phaseStateUpdatedAt: T_NOW,
      lastSseEventAt: T_NOW,
      turnRetryContext: null,
    });
    expect(statusText()).toMatch(/model overloaded — retrying in 8s.*retry 4\/5 after model overloaded/i);
  });

  // Disambiguation: llm_requesting and awaiting_user_response both
  // previously rendered the word "awaiting response", which conflated
  // "waiting on the LLM" with "waiting on the human user". The fix
  // qualifies the LLM case with "LLM response" and rewrites the user
  // case as a direct second-person address.
  it('renders "awaiting LLM response Ns" for llm_requesting (pre-first-byte)', () => {
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 1 },
      phaseStateUpdatedAt: T_NOW - 4_000,
      lastSseEventAt: T_NOW - 1_000,
    });
    expect(statusText()).toMatch(/awaiting LLM response.*4s/i);
    // Negative-case the ambiguous prose to make sure the old label
    // can't sneak back in.
    expect(statusText()).not.toMatch(/^awaiting response\b/i);
  });

  it('renders "awaiting your reply" for awaiting_user_response', () => {
    renderStateBar({
      convState: {
        type: 'awaiting_user_response',
        questions: [
          {
            question: 'Which option?',
            header: 'Pick one',
            options: [{ label: 'A' }, { label: 'B' }],
            multiSelect: false,
          },
        ],
      },
      // awaiting_user_response is not a working phase — no counter,
      // and the prose must not mention "LLM response".
    });
    expect(statusText()).toMatch(/awaiting your reply/i);
    expect(statusText()).not.toMatch(/awaiting LLM response/i);
    expect(statusText()).not.toMatch(/^awaiting response\b/i);
    const dot = document.querySelector('.dot');
    expect(dot?.className).toMatch(/approval/);
  });

  it('switches to "streaming" (no counter) once first byte arrives (REQ-WPV-007)', () => {
    renderStateBar({
      convState: { type: 'llm_requesting', attempt: 1 },
      phaseStateUpdatedAt: T_NOW - 4_000,
      lastSseEventAt: T_NOW - 1_000,
      firstByteRequestId: 'req-abc',
    });
    expect(statusText()).toMatch(/^streaming$/i);
    // The pre-first-byte "awaiting LLM response Ns" form must NOT be present once
    // the first byte has arrived.
    expect(statusText()).not.toMatch(/awaiting LLM response.*4s/i);
    const dot = document.querySelector('.dot');
    expect(dot?.className).toMatch(/working/);
  });

  it('keeps the elapsed counter for non-llm working phases even with firstByteRequestId set', () => {
    // First byte applies only to llm_requesting-family states; a
    // tool_executing phase keeps its elapsed counter even if a
    // first-byte signal from a prior LLM request is still on the atom.
    renderStateBar({
      convState: { type: 'tool_executing', current_tool: { id: 'bash-1', name: 'bash', input: {} }, remaining_tools: [] },
      phaseStateUpdatedAt: T_NOW - 9_000,
      lastSseEventAt: T_NOW - 1_000,
      firstByteRequestId: 'req-prior',
    });
    expect(statusText()).not.toMatch(/^streaming$/i);
    expect(statusText()).toMatch(/\b9s\b/);
  });

  it('shows BOTH offline chip + last-known activity during offline (REQ-WPV-005)', () => {
    const { rerender } = render(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'tool_executing', current_tool: { id: 'bash-1', name: 'bash', input: {} }, remaining_tools: [] }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          phaseStateUpdatedAt={T_NOW - 8_000}
          lastSseEventAtRef={{ current: T_NOW - 1_000 }}
        />
      </MemoryRouter>,
    );
    rerender(
      <MemoryRouter>
        <StateBar
          conversation={makeConversation()}
          convState={{ type: 'tool_executing', current_tool: { id: 'bash-1', name: 'bash', input: {} }, remaining_tools: [] }}
          connectionState="offline"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={200_000}
          phaseStateUpdatedAt={T_NOW - 8_000}
          lastSseEventAtRef={{ current: T_NOW - 1_000 }}
        />
      </MemoryRouter>,
    );
    expect(statusText()).toMatch(/^offline.*last.*8s/i);
    const dot = document.querySelector('.dot');
    expect(dot?.className).toMatch(/offline/);
  });
});

describe('StateBar desktop identity layout', () => {
  it('shows human conversation and project identity with explicit branch labels and PR authority', async () => {
    renderStateBar({
      prStatus: mockPrStatus({
        found: true,
        number: 12,
        title: 'Desktop identity redesign',
        url: 'https://github.com/scottopell/phoenix-ide/pull/12',
        state: 'OPEN',
        draft: false,
        base: 'main',
        head: 'task-123-pr-status',
        display_state: 'open',
        check_state: 'passing',
      }),
    });

    expect(screen.getByText('Track PR status')).toBeInTheDocument();
    expect(screen.getByText('Work')).toBeInTheDocument();
    expect(screen.queryByText('phoenix-ide')).not.toBeInTheDocument();
    expect(screen.getByText('Task branch')).toBeInTheDocument();
    expect(screen.getAllByText('Branch')).toHaveLength(1);
    expect(screen.getByText('task-123-pr-status')).toBeInTheDocument();
    expect(screen.getByText('from')).toBeInTheDocument();
    expect(screen.getByText('main')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: /#12 checks ✓/i })).toBeInTheDocument();
    expect(screen.getAllByText('track-pr-status')).not.toHaveLength(0);
  });

  it('normalizes mode and model casing for desktop branch conversations', () => {
    renderStateBar({
      conversation: makeConversation({
        slug: 'feature-followup',
        task_title: 'Tidy follow-up',
        conv_mode_label: 'bRaNcH',
        model: 'Claude-Sonnet-5',
        branch_name: 'feature/existing-branch',
        base_branch: 'develop',
        cwd: '/Users/scott/projects/phoenix-ide',
      }),
    });

    expect(screen.getAllByText('Branch')).toHaveLength(2);
    expect(screen.getByText('Existing branch')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    expect(screen.getByText('Claude-Sonnet-5')).toBeInTheDocument();
    expect(screen.getByText('feature/existing-branch')).toBeInTheDocument();
    expect(screen.getByText('develop')).toBeInTheDocument();
  });
  it('prefers worktree_path for desktop project tooltip metadata', () => {
    renderStateBar({
      conversation: makeConversation({
        slug: 'proj-slug',
        task_title: null,
        branch_name: null,
        base_branch: null,
        cwd: '/repo/.phoenix/worktrees/conv-1',
        worktree_path: '/Users/scott/projects/phoenix-ide',
        project_name: null,
      }),
    });

    expect(screen.getByText('phoenix-ide')).toHaveAttribute('title', '/Users/scott/projects/phoenix-ide');
  });
});

describe('StateBar mobile layout', () => {
  beforeEach(() => {
    setMobileViewport(true);
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: vi.fn().mockResolvedValue(undefined) },
    });
  });

  it('keeps collapsed mobile sparse and exposes explore details when expanded', () => {
    renderStateBar({
      conversation: makeConversation({
        slug: 'explore-long-project',
        conv_mode_label: 'Explore',
        cwd: '/Users/scott/projects/phoenix-ide',
        worktree_path: null,
        branch_name: null,
        base_branch: 'main',
        task_title: null,
        project_name: 'Phoenix IDE',
      }),
    });

    expect(screen.getByText('explore-long-project')).toBeInTheDocument();
    expect(screen.getByText('ready')).toBeInTheDocument();
    expect(screen.queryByText(/read-only/i)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /copy full working directory/i })).not.toBeInTheDocument();

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);

    expect(screen.getByTitle(/Explore mode/i)).toHaveTextContent('Explore');
    expect(screen.getByText('Approval-scoped access')).toBeInTheDocument();
    expect(screen.getByText('claude-sonnet-5-5')).toBeInTheDocument();
    expect(screen.getByText('…/projects/phoenix-ide')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /copy full working directory .*phoenix-ide/i })).toBeInTheDocument();
    expect(screen.queryByText('Phoenix IDE')).not.toBeInTheDocument();
    expect(screen.queryByText('main')).not.toBeInTheDocument();
  });

  it('uses the displayed worktree path for mobile tooltip and copy action', () => {
    const { container } = renderStateBar({
      conversation: makeConversation({
        cwd: '/repo/original',
        worktree_path: '/repo/.phoenix/worktrees/worktree-1',
      }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    const copy = screen.getByRole('button', { name: /copy full working directory .*worktree-1/i });
    expect(container.querySelector('.statebar-mobile-path')).toHaveAttribute('title', '/repo/.phoenix/worktrees/worktree-1');
    expect(container.querySelector('.statebar-mobile-path')).toHaveTextContent('…/worktrees/worktree-1');
    fireEvent.click(copy);
    expect(navigator.clipboard.writeText).toHaveBeenCalledWith('/repo/.phoenix/worktrees/worktree-1');
  });

  it.each([
    { cwd: '/repo/project ', worktree_path: null, expected: '/repo/project ' },
    { cwd: '/repo/original', worktree_path: '/repo/worktree ', expected: '/repo/worktree ' },
  ])('copies the exact mobile working directory', ({ cwd, worktree_path, expected }) => {
    renderStateBar({ conversation: makeConversation({ cwd, worktree_path }) });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByRole('button', { name: /copy full working directory/i }));
    expect(navigator.clipboard.writeText).toHaveBeenCalledWith(expected);
  });

  it('renders work task, branch, PR, context, cwd copy, model, and file action without base branch', () => {
    const onOpenFiles = vi.fn();
    renderStateBar({
      onOpenFiles,
      contextWindowUsed: 170_000,
      modelContextWindow: 200_000,
      prStatus: mockPrStatus({
        found: true,
        number: 12,
        title: 'Mobile StateBar',
        url: 'https://github.com/scottopell/phoenix-ide/pull/12',
        state: 'OPEN',
        draft: false,
        base: 'main',
        head: 'task-56004-redesign-mobile-state-bar',
        display_state: 'open',
        check_state: 'passing',
      }),
    });

    fireEvent.click(screen.getByRole('button', { name: /browse project files/i }));
    expect(onOpenFiles).toHaveBeenCalledTimes(1);
    expect(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!).toHaveAttribute('aria-expanded', 'false');

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);

    expect(screen.getByText('Work')).toBeInTheDocument();
    expect(screen.getByText(/Task branch/i)).toBeInTheDocument();
    expect(screen.getByText('Track PR status')).toBeInTheDocument();
    expect(screen.getByText('task-123-pr-status')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: /#12 checks ✓/i })).toBeInTheDocument();
    expect(screen.getByText('170k / 200k')).toBeInTheDocument();
    expect(screen.getByText('claude-sonnet-5-5')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /copy full working directory/i })).toBeInTheDocument();
    expect(screen.queryByText('main')).not.toBeInTheDocument();
  });

  it('renders branch mode branch identity without task title or base branch', () => {
    renderStateBar({
      conversation: makeConversation({
        conv_mode_label: 'Branch',
        task_title: null,
        branch_name: 'feature/existing-branch',
        base_branch: 'develop',
        cwd: '/repo/product',
      }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);

    expect(screen.getByTitle(/Branch mode/i)).toHaveTextContent('Branch');
    expect(screen.getByText(/Existing branch/i)).toBeInTheDocument();
    expect(screen.getByText('feature/existing-branch')).toBeInTheDocument();
    expect(screen.queryByText('Track PR status')).not.toBeInTheDocument();
    expect(screen.queryByText('develop')).not.toBeInTheDocument();
  });

  it('reproduces unapproved Product without the former false Full access label', () => {
    renderStateBar({ conversation: makeConversation({
      conv_mode_label: 'Product', runtime_role: 'user', task_title: null,
      branch_name: null, state: { type: 'idle' },
    }) });
    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    const mode = screen.getByTitle(/Product mode: design\/planning provenance/i);
    expect(mode).toHaveTextContent('Product');
    expect(mode.title).toContain('restricted tools; Bash is sandboxed when available');
    expect(mode.title).toContain('Effective access is not reported here');
    expect(screen.getByText('Design · approval-scoped')).toBeVisible();
    expect(screen.queryByText(/full access|read-only/i)).not.toBeInTheDocument();
  });

  it.each(['Future Mode', '', undefined])('does not claim full access for an unavailable mode: %s', (conv_mode_label) => {
    const conversation = makeConversation();
    delete conversation.conv_mode_label;
    if (conv_mode_label !== undefined) conversation.conv_mode_label = conv_mode_label;
    renderStateBar({ conversation });
    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    expect(screen.queryByText(/full access/i)).not.toBeInTheDocument();
    if (conv_mode_label) {
      expect(screen.getByText('Access unavailable')).toBeVisible();
      expect(screen.getByTitle('Effective access is unavailable for this mode')).toHaveTextContent(/Future mode/i);
    }
  });

  it('recomputes mode and role text across Product, Work, retained Explore and Coordinator transitions', () => {
    const props: ComponentProps<typeof StateBar> = {
      conversation: makeConversation({ conv_mode_label: 'Product', runtime_role: 'user' }),
      convState: { type: 'idle' }, contextWindowUsed: 0, modelContextWindow: 200_000,
      connectionState: 'connected', connectionAttempt: 0, nextRetryIn: 0,
    };
    const { rerender } = render(<StateBar {...props} />, { wrapper: MemoryRouter });
    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    expect(screen.getByText('Design · approval-scoped')).toBeVisible();
    rerender(<StateBar {...props} conversation={makeConversation({ conv_mode_label: 'Work', runtime_role: 'user' })} />);
    expect(screen.getByTitle('Work mode: task branch')).toHaveTextContent('Work');
    expect(screen.queryByText('Design · approval-scoped')).not.toBeInTheDocument();
    rerender(<StateBar {...props} conversation={makeConversation({ conv_mode_label: 'Explore', runtime_role: 'user', task_title: 'Approved objective', work_scope_id: 'scope-with-approved-authority' })} />);
    expect(screen.getByText('Approval-scoped access')).toBeVisible();
    expect(screen.queryByText(/read-only/i)).not.toBeInTheDocument();
    rerender(<StateBar {...props} conversation={makeConversation({ conv_mode_label: 'Work', runtime_role: 'coordinator' })} />);
    expect(screen.getByText('Coordinator tools')).toBeVisible();
    expect(screen.getByTitle(/Coordinator role:/)).toHaveTextContent('Coordinator');
    expect(screen.queryByText('Approval-scoped access')).not.toBeInTheDocument();
    expect(screen.queryByText(/full access/i)).not.toBeInTheDocument();
  });

  it('renders direct fallback mode and cwd without separate project name', () => {
    renderStateBar({
      conversation: makeConversation({
        conv_mode_label: 'Direct',
        cwd: '/Users/scott/projects/direct-project',
        worktree_path: null,
        branch_name: null,
        base_branch: null,
        task_title: null,
        project_name: 'Direct Project',
      }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);

    expect(screen.getByText('Direct')).toBeInTheDocument();
    expect(screen.getByText(/Local writes/i)).toBeInTheDocument();
    expect(screen.getByText('…/projects/direct-project')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /copy full working directory .*direct-project/i })).toBeInTheDocument();
    expect(screen.queryByText('Direct Project')).not.toBeInTheDocument();
  });

  it('does not mount an empty desktop secondary row', () => {
    const { container } = renderStateBar({
      conversation: makeConversation({
        conv_mode_label: 'Direct',
        branch_name: null,
        base_branch: null,
        task_title: null,
      }),
    });

    expect(container.querySelector('.statebar-line2')).toBeNull();
  });

  it('keeps active-PR selection in StateBar when the terminal active PR cannot be represented by the rail', () => {
    const selection = makeSelection({
      active_pr: {
        pr: { repo_owner: 'o', repo_name: 'r', pr_number: 12 },
        provenance: 'pinned',
      },
      associated_prs: [
        {
          ...makeSelection().associated_prs[0]!,
          state: 'MERGED',
          display_state: 'merged',
        },
        {
          ...makeSelection().associated_prs[0]!,
          pr_number: 13,
          title: 'Still open',
          url: 'https://github.com/o/r/pull/13',
          head: 'task-124',
        },
      ],
    });
    renderStateBar({
      prStatus: mockPrStatus({ found: true, number: 12, display_state: 'merged', selection }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    expect(screen.getByTestId('active-pr-selector-trigger')).toBeInTheDocument();
  });

  it('keeps active-PR selection in StateBar while the mobile PR rail is hidden', () => {
    const selection = makeSelection();
    delete selection.active_pr;
    selection.associated_prs.push({
      ...selection.associated_prs[0]!,
      pr_number: 13,
      title: 'Second open PR',
      url: 'https://github.com/o/r/pull/13',
      head: 'task-124',
    });
    renderStateBar({
      convState: { type: 'awaiting_llm' },
      prStatus: mockPrStatus({ found: false, selection }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i }).at(-1)!);
    expect(screen.getByTestId('active-pr-selector-trigger')).toBeInTheDocument();
  });

  it('keeps model picker enablement and file button keyboard behavior on mobile', () => {
    const onUpgradeModel = vi.fn();
    const onOpenFiles = vi.fn();
    renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      onOpenFiles,
    });

    fireEvent.keyDown(screen.getByRole('button', { name: /browse project files/i }), { key: 'Enter' });
    fireEvent.click(screen.getByRole('button', { name: /browse project files/i }));
    expect(onOpenFiles).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(screen.getAllByRole('button', { name: /expand status bar/i })[0]!, { key: 'Enter' });
    expect(screen.getByTitle(/Model: claude-sonnet-5-5/i)).toBeInTheDocument();

    fireEvent.click(screen.getByTitle(/Model: claude-sonnet-5-5/i));
    const dialog = screen.getByRole('dialog', { name: /model, effort, and speed/i });
    expect(dialog.parentElement).toBe(document.body);
    expect(screen.getByRole('radiogroup', { name: /select model/i })).toBeInTheDocument();
    expect(screen.getByRole('radiogroup', { name: /select effort/i })).toBeInTheDocument();
  });

  it('uses one tab stop per radio group and moves it with arrow selection', () => {
    renderStateBar({
      availableModels: pickerModels,
      conversation: makeConversation({ model: 'gpt-6.2-sol' }),
      onUpgradeModel: vi.fn(),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    const modelGroup = screen.getByRole('radiogroup', { name: /select model/i });
    const modelRadios = within(modelGroup).getAllByRole('radio');
    expect(modelRadios.filter((radio) => radio.tabIndex === 0)).toHaveLength(1);
    const selectedModel = within(modelGroup).getByRole('radio', { name: /gpt-6.2-sol/i });
    expect(selectedModel).toHaveAttribute('tabindex', '0');

    for (const label of [/select effort/i, /select speed/i]) {
      const group = screen.getByRole('radiogroup', { name: label });
      expect(within(group).getAllByRole('radio').filter((radio) => radio.tabIndex === 0)).toHaveLength(1);
    }

    fireEvent.keyDown(selectedModel, { key: 'ArrowDown' });
    expect(modelRadios.filter((radio) => radio.tabIndex === 0)).toHaveLength(1);
    expect(modelRadios[modelRadios.indexOf(selectedModel) + 1]).toHaveAttribute('tabindex', '0');
  });

  it('keeps staged configuration open and restores focus to the details toggle across compact-layout changes', async () => {
    const updateCompactLayout = setMobileViewport(true);
    renderStateBar({
      availableModels: pickerModels,
      conversation: makeConversation({ model: 'gpt-6.2-sol' }),
      onUpgradeModel: vi.fn(),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    const compactTrigger = screen.getByTitle(/Model: gpt-6.2-sol/i);
    fireEvent.click(compactTrigger);
    fireEvent.click(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i }));
    const dialog = screen.getByRole('dialog', { name: /model, effort, and speed/i });

    act(() => updateCompactLayout(false));

    expect(compactTrigger).not.toBeInTheDocument();
    const detailsToggle = screen.getByText('Details');
    expect(screen.getByRole('dialog', { name: /model, effort, and speed/i })).toBe(dialog);
    expect(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i })).toHaveAttribute('aria-checked', 'true');

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => expect(detailsToggle).toHaveFocus());
  });

  it('sends explicit effort changes from the state bar', () => {
    const onUpgradeModel = vi.fn();
    renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      conversation: makeConversation({ effort: null }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: claude-sonnet-5-5/i));
    fireEvent.click(screen.getByRole('radio', { name: 'High' }));
    expect(onUpgradeModel).not.toHaveBeenCalled();
    expect(screen.getByRole('radio', { name: 'High' })).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    expect(onUpgradeModel).toHaveBeenCalledWith('claude-sonnet-5-5', 'high', 'standard');
  });

  it('stages Fast independently and applies model, effort, and speed once', () => {
    const onUpgradeModel = vi.fn();
    renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      conversation: makeConversation({ model: 'gpt-6.2-sol' }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    const speedGroup = screen.getByRole('radiogroup', { name: /select speed/i });
    expect(speedGroup).toBeInTheDocument();
    fireEvent.click(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i }));

    expect(onUpgradeModel).not.toHaveBeenCalled();
    expect(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i })).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(onUpgradeModel).toHaveBeenCalledTimes(1);
    expect(onUpgradeModel).toHaveBeenCalledWith('gpt-6.2-sol', null, 'fast');
  });

  it('resets staged Fast to Standard when switching to an unsupported model', () => {
    const onUpgradeModel = vi.fn();
    renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      conversation: makeConversation({ model: 'gpt-6.2-sol', service_tier: 'fast' }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    expect(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i })).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(screen.getByRole('radio', { name: /claude-opus-5-5/i }));

    expect(screen.queryByRole('radiogroup', { name: /select speed/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(onUpgradeModel).toHaveBeenCalledWith('claude-opus-5-5', null, 'standard');
  });

  it('cancels staged model and effort without mutation', async () => {
    const onUpgradeModel = vi.fn();
    renderStateBar({ availableModels: pickerModels, onUpgradeModel });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    const trigger = screen.getByTitle(/Model: claude-sonnet-5-5/i);
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole('radio', { name: /claude-opus-5-5/i }));
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));

    expect(onUpgradeModel).not.toHaveBeenCalled();
    await waitFor(() => expect(trigger).toHaveFocus());
  });

  it('ignores a late mutation completion after navigating away and back', async () => {
    let rejectFirst!: (error: Error) => void;
    const onUpgradeModel = vi.fn(() => new Promise<void>((_resolve, reject) => { rejectFirst = reject; }));
    const { rerender } = renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      conversation: makeConversation({ id: 'conversation-a', model: 'gpt-6.2-sol' }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    fireEvent.click(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i }));
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    const stateBar = (id: string) => (
      <MemoryRouter>
        <StateBar
          conversation={makeConversation({ id, model: 'gpt-6.2-sol' })}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={272_000}
          availableModels={pickerModels}
          onUpgradeModel={onUpgradeModel}
        />
      </MemoryRouter>
    );
    rerender(stateBar('conversation-b'));
    rerender(stateBar('conversation-a'));
    rejectFirst(new Error('stale failure'));

    await waitFor(() => expect(screen.queryByText('stale failure')).not.toBeInTheDocument());
    expect(screen.queryByRole('dialog', { name: /model, effort, and speed/i })).not.toBeInTheDocument();
  });

  it('stages an available model when the persisted model is no longer in the catalog', () => {
    const onUpgradeModel = vi.fn();
    renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      conversation: makeConversation({ model: 'removed-model', effort: 'max', service_tier: 'fast' }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: removed-model/i));

    const modelGroup = screen.getByRole('radiogroup', { name: /select model/i });
    const selected = within(modelGroup).getByRole('radio', { checked: true });
    expect(selected).toHaveAccessibleName(/claude-sonnet-5-5/i);
    expect(selected).toHaveAttribute('tabindex', '0');
    expect(within(modelGroup).queryByText('removed-model')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(onUpgradeModel).toHaveBeenCalledWith('claude-sonnet-5-5', null, 'standard');
  });

  it('reconciles the staged tuple when the model catalog refreshes', async () => {
    const onUpgradeModel = vi.fn();
    const conversation = makeConversation({ model: 'gpt-6.2-sol', effort: 'high', service_tier: 'fast' });
    const stateBar = (models: ModelInfo[]) => (
      <MemoryRouter>
        <StateBar
          conversation={conversation}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={272_000}
          availableModels={models}
          onUpgradeModel={onUpgradeModel}
        />
      </MemoryRouter>
    );
    const { rerender } = render(stateBar(pickerModels));

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    expect(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i })).toHaveAttribute('aria-checked', 'true');

    const refreshedModels = pickerModels.filter((model) => model.id !== 'gpt-6.2-sol');
    act(() => rerender(stateBar(refreshedModels)));

    const modelGroup = screen.getByRole('radiogroup', { name: /select model/i });
    const selected = await within(modelGroup).findByRole('radio', { checked: true });
    expect(selected).toHaveAccessibleName(/claude-sonnet-5-5/i);
    expect(selected).toHaveAttribute('tabindex', '0');
    expect(screen.queryByRole('radiogroup', { name: /select speed/i })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(onUpgradeModel).toHaveBeenCalledWith('claude-sonnet-5-5', 'high', 'standard');
  });

  it('reconciles staged effort and speed when catalog capabilities change', () => {
    const onUpgradeModel = vi.fn();
    const conversation = makeConversation({ model: 'gpt-6.2-sol', effort: 'high', service_tier: 'fast' });
    const stateBar = (models: ModelInfo[]) => (
      <MemoryRouter>
        <StateBar
          conversation={conversation}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={272_000}
          availableModels={models}
          onUpgradeModel={onUpgradeModel}
        />
      </MemoryRouter>
    );
    const { rerender } = render(stateBar(pickerModels));

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));

    const refreshedModels = pickerModels.map((model) => model.id === 'gpt-6.2-sol'
      ? {
          ...model,
          effort_capabilities: { support: 'supported' as const, levels: ['low' as const], native_default: { known: 'low' as const } },
          service_tier_capabilities: 'unsupported' as const,
        }
      : model);
    act(() => rerender(stateBar(refreshedModels)));

    expect(screen.getByRole('radio', { name: /gpt-6.2-sol/i })).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByRole('radio', { name: /Effort: default \(Low\)/i })).toHaveAttribute('aria-checked', 'true');
    expect(screen.queryByRole('radio', { name: 'High' })).not.toBeInTheDocument();
    expect(screen.queryByRole('radiogroup', { name: /select speed/i })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(onUpgradeModel).toHaveBeenCalledWith('gpt-6.2-sol', null, 'standard');
  });

  it('keeps the submitted tuple frozen until a pending update settles', async () => {
    let rejectUpdate!: (error: Error) => void;
    const onUpgradeModel = vi.fn(() => new Promise<void>((_resolve, reject) => { rejectUpdate = reject; }));
    const conversation = makeConversation({ model: 'gpt-6.2-sol', effort: null, service_tier: 'standard' });
    const stateBar = (models: ModelInfo[]) => (
      <MemoryRouter>
        <StateBar
          conversation={conversation}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={272_000}
          availableModels={models}
          onUpgradeModel={onUpgradeModel}
        />
      </MemoryRouter>
    );
    const { rerender } = render(stateBar(pickerModels));

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    fireEvent.click(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i }));
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    const refreshedModels = pickerModels.filter((model) => model.id !== 'gpt-6.2-sol');
    act(() => rerender(stateBar(refreshedModels)));

    expect(screen.getByRole('radio', { name: /gpt-6.2-sol/i })).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i })).toHaveAttribute('aria-checked', 'true');

    rejectUpdate(new Error('Update failed'));
    expect(await screen.findByRole('alert')).toHaveTextContent('Update failed');
    expect(screen.getByRole('radio', { name: /claude-sonnet-5-5/i })).toHaveAttribute('aria-checked', 'true');
    expect(screen.queryByRole('radiogroup', { name: /select speed/i })).not.toBeInTheDocument();
  });

  it('discards staged configuration when the persisted tuple changes for the same conversation', () => {
    const onUpgradeModel = vi.fn();
    const initialConversation = makeConversation({
      id: 'same-conversation',
      model: 'gpt-6.2-sol',
      effort: 'high',
      service_tier: 'standard',
    });
    const renderPicker = (conversation: Conversation) => (
      <MemoryRouter>
        <StateBar
          conversation={conversation}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={272_000}
          availableModels={pickerModels}
          onUpgradeModel={onUpgradeModel}
        />
      </MemoryRouter>
    );
    const { rerender } = render(renderPicker(initialConversation));

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    fireEvent.click(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i }));

    act(() => rerender(renderPicker({
      ...initialConversation,
      model: 'claude-sonnet-5-5',
      effort: 'low',
      service_tier: 'standard',
    })));

    expect(screen.queryByRole('dialog', { name: /model, effort, and speed/i })).not.toBeInTheDocument();
    expect(onUpgradeModel).not.toHaveBeenCalled();
  });

  it('discards staged configuration when the mounted conversation identity changes', () => {
    const onUpgradeModel = vi.fn();
    const { rerender } = renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      conversation: makeConversation({ id: 'conversation-a', model: 'gpt-6.2-sol' }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    fireEvent.click(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i }));

    const legacyConversation = makeConversation({ id: 'conversation-b' });
    delete (legacyConversation as Partial<Conversation>).model;

    rerender(
      <MemoryRouter>
        <StateBar
          conversation={legacyConversation}
          convState={{ type: 'idle' }}
          connectionState="connected"
          connectionAttempt={0}
          nextRetryIn={null}
          contextWindowUsed={0}
          modelContextWindow={272_000}
          availableModels={pickerModels}
          onUpgradeModel={onUpgradeModel}
        />
      </MemoryRouter>,
    );

    expect(screen.queryByRole('dialog', { name: /model, effort, and speed/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByTitle(/Model: default/i));
    const modelGroup = screen.getByRole('radiogroup', { name: /select model/i });
    expect(within(modelGroup).getAllByRole('radio').filter((radio) => radio.tabIndex === 0)).toHaveLength(1);
    expect(within(modelGroup).getAllByRole('radio')[0]).toHaveAttribute('tabindex', '0');
  });

  it('freezes staged controls while the atomic update is pending', async () => {
    let resolveUpdate!: () => void;
    const onUpgradeModel = vi.fn(() => new Promise<void>((resolve) => { resolveUpdate = resolve; }));
    renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      conversation: makeConversation({ model: 'gpt-6.2-sol' }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: gpt-6.2-sol/i));
    fireEvent.click(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i }));
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    expect(screen.getByRole('dialog', { name: /model, effort, and speed/i })).toHaveAttribute('aria-busy', 'true');
    expect(screen.getByRole('radio', { name: /Fast Approximately 1.5x speed, increased usage/i })).toBeDisabled();
    expect(screen.getByRole('checkbox', { name: /show all models/i })).toBeDisabled();
    expect(screen.getByRole('radio', { name: /claude-opus-5-5/i })).toBeDisabled();

    resolveUpdate();
    await waitFor(() => expect(screen.queryByRole('dialog', { name: /model, effort, and speed/i })).not.toBeInTheDocument());
  });

  it('keeps a failed atomic update open with retryable error feedback', async () => {
    const onUpgradeModel = vi.fn().mockRejectedValue(new Error('Model update failed'));
    renderStateBar({ availableModels: pickerModels, onUpgradeModel });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: claude-sonnet-5-5/i));
    fireEvent.click(screen.getByRole('radio', { name: /claude-opus-5-5/i }));
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    expect(await screen.findByRole('alert')).toHaveTextContent('Model update failed');
    expect(screen.getByRole('dialog', { name: /model, effort, and speed/i })).toBeInTheDocument();
  });

  it('preserves compatible effort when switching models', () => {
    const onUpgradeModel = vi.fn();
    const models: ModelInfo[] = [
      ...pickerModels,
      {
        id: 'claude-opus-compatible',
        provider: 'anthropic',
        description: '',
        context_window: 1_000_000,
        recommended: true,
        effort_capabilities: {
          support: 'supported',
          levels: ['low', 'medium', 'high'],
          native_default: { known: 'high' },
        },
      },
    ];
    renderStateBar({
      availableModels: models,
      onUpgradeModel,
      conversation: makeConversation({ effort: 'high' }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: claude-sonnet-5-5/i));
    fireEvent.click(screen.getByRole('radio', { name: /claude-opus-compatible/i }));
    expect(onUpgradeModel).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    expect(onUpgradeModel).toHaveBeenCalledWith('claude-opus-compatible', 'high', 'standard');
  });

  it('resets incompatible effort to model default when switching models', () => {
    const onUpgradeModel = vi.fn();
    renderStateBar({
      availableModels: pickerModels,
      onUpgradeModel,
      conversation: makeConversation({ effort: 'high' }),
    });

    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(/Model: claude-sonnet-5-5/i));
    fireEvent.click(screen.getByRole('radio', { name: /claude-opus-5-5/i }));
    expect(screen.getByText(/Effort controls are unavailable because this model's effort capabilities are unknown/i)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    expect(onUpgradeModel).toHaveBeenCalledWith('claude-opus-5-5', null, 'standard');
  });
});

describe('StateBar access plans', () => {
  const effort = { support: 'supported', levels: ['low', 'medium', 'high'] } as const;
  const planModels: ModelInfo[] = [
    {
      id: 'gpt-6.2-sol', provider: 'OpenAI', description: 'Multi-plan', context_window: 272_000, recommended: true,
      effort_capabilities: { support: 'supported', levels: ['low', 'medium', 'high'] },
      service_tier_capabilities: 'supported',
      default_access_plan: 'codex',
      access_plans: [
        { plan: 'codex', context_window: 272_000, effort_capabilities: { ...effort, levels: [...effort.levels] }, service_tier_capabilities: 'supported' },
        { plan: 'openai', context_window: 1_000_000, effort_capabilities: { support: 'supported', levels: ['low'] }, service_tier_capabilities: 'unsupported' },
      ],
    },
    {
      id: 'claude-sonnet-5-5', provider: 'Anthropic', description: 'Single-plan', context_window: 200_000, recommended: true,
      effort_capabilities: { support: 'supported', levels: ['low', 'high'] },
      service_tier_capabilities: 'unsupported',
      default_access_plan: 'anthropic',
      access_plans: [
        { plan: 'anthropic', context_window: 200_000, effort_capabilities: { support: 'supported', levels: ['low', 'high'] }, service_tier_capabilities: 'unsupported' },
      ],
    },
  ];

  beforeEach(() => { setMobileViewport(true); });

  const openPicker = (model: string) => {
    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    fireEvent.click(screen.getByTitle(new RegExp(`Model: ${model}`, 'i')));
  };

  it('sends an explicit plan for (m, default) -> (m, alt) -> (m, default)', async () => {
    const onUpgradeModel = vi.fn();
    const first = renderStateBar({
      availableModels: planModels,
      onUpgradeModel,
      conversation: makeConversation({ model: 'gpt-6.2-sol', access_plan: 'codex', effort: null }),
    });
    openPicker('gpt-6.2-sol');
    const planSelect = screen.getByRole('combobox', { name: 'Access plan' });
    expect(planSelect).toHaveValue('codex');
    fireEvent.change(planSelect, { target: { value: 'openai' } });
    expect(screen.queryByRole('radiogroup', { name: /select speed/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    await waitFor(() => expect(onUpgradeModel).toHaveBeenCalledWith('gpt-6.2-sol', null, 'standard', 'openai'));
    first.unmount();

    onUpgradeModel.mockClear();
    renderStateBar({
      availableModels: planModels,
      onUpgradeModel,
      conversation: makeConversation({ model: 'gpt-6.2-sol', access_plan: 'openai', effort: null }),
    });
    openPicker('gpt-6.2-sol');
    const nextSelect = screen.getByRole('combobox', { name: 'Access plan' });
    expect(nextSelect).toHaveValue('openai');
    fireEvent.change(nextSelect, { target: { value: 'codex' } });
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    await waitFor(() => expect(onUpgradeModel).toHaveBeenCalledWith('gpt-6.2-sol', null, 'standard', 'codex'));
  });

  it('resets effort the plan does not support', () => {
    renderStateBar({
      availableModels: planModels,
      onUpgradeModel: vi.fn(),
      conversation: makeConversation({ model: 'gpt-6.2-sol', access_plan: 'codex', effort: 'high' }),
    });
    openPicker('gpt-6.2-sol');
    expect(screen.getByRole('radio', { name: 'High' })).toHaveAttribute('aria-checked', 'true');
    fireEvent.change(screen.getByRole('combobox', { name: 'Access plan' }), { target: { value: 'openai' } });
    expect(screen.queryByRole('radio', { name: 'High' })).not.toBeInTheDocument();
  });

  it('keeps settings and the pinned plan when a listing no longer advertises it', async () => {
    const onUpgradeModel = vi.fn();
    renderStateBar({
      availableModels: planModels,
      onUpgradeModel,
      conversation: makeConversation({
        model: 'claude-sonnet-5-5', access_plan: 'company', effort: 'high', service_tier: 'fast',
      }),
    });
    openPicker('claude-sonnet-5-5');
    expect(screen.getByRole('combobox', { name: 'Access plan' })).toHaveValue('company');
    fireEvent.click(screen.getByRole('radio', { name: 'Low' }));
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    await waitFor(() => expect(onUpgradeModel).toHaveBeenCalledWith('claude-sonnet-5-5', 'low', 'fast'));
  });

  it('hides the plan select for single-plan models', () => {
    renderStateBar({
      availableModels: planModels,
      onUpgradeModel: vi.fn(),
      conversation: makeConversation({ model: 'claude-sonnet-5-5', access_plan: 'anthropic' }),
    });
    openPicker('claude-sonnet-5-5');
    expect(screen.queryByRole('combobox', { name: 'Access plan' })).not.toBeInTheDocument();
  });

  it('shows the pinned plan on the model control, including plans no longer listed', () => {
    const multi = renderStateBar({
      availableModels: planModels,
      onUpgradeModel: vi.fn(),
      conversation: makeConversation({ model: 'gpt-6.2-sol', access_plan: 'openai' }),
    });
    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    expect(screen.getByTitle(/Model: gpt-6.2-sol/i)).toHaveTextContent('via openai');
    multi.unmount();

    const single = renderStateBar({
      availableModels: planModels,
      onUpgradeModel: vi.fn(),
      conversation: makeConversation({ model: 'claude-sonnet-5-5', access_plan: 'anthropic' }),
    });
    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    expect(screen.getByTitle(/Model: claude-sonnet-5-5/i)).toHaveTextContent('via anthropic');
    single.unmount();

    renderStateBar({
      availableModels: planModels,
      onUpgradeModel: vi.fn(),
      conversation: makeConversation({ model: 'claude-sonnet-5-5', access_plan: 'retired' }),
    });
    fireEvent.click(screen.getAllByRole('button', { name: /expand status bar/i })[0]!);
    const plan = document.querySelector('.conv-model-plan--unlisted');
    expect(plan).toHaveTextContent('via retired (unlisted)');
  });
});
