import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { api, type McpReloadResult, type McpServerStatus } from '../api';
import { McpConnectionsPage } from '../pages/McpConnectionsPage';
import { McpStatusPanel } from './McpStatusPanel';

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>();
  return {
    ...actual,
    api: {
      ...actual.api,
      getMcpStatus: vi.fn(),
      reloadMcp: vi.fn(),
    },
  };
});

const getMcpStatus = vi.mocked(api.getMcpStatus);
const reloadMcp = vi.mocked(api.reloadMcp);
const emptyReload: McpReloadResult = {
  added: [],
  removed: [],
  restarted: [],
  unchanged: [],
  failed: [],
};

beforeEach(() => {
  getMcpStatus.mockReset().mockResolvedValue([]);
  reloadMcp.mockReset().mockResolvedValue(emptyReload);
});

afterEach(() => vi.useRealTimers());

const healthy: McpServerStatus = {
  name: 'healthy', state: 'ready', transport: 'http', auth: 'none',
  tool_count: 1, tools: ['report'], enabled: true,
};

describe('McpStatusPanel', () => {
  it('shows background recovery and keeps expanded diagnostics current after readiness', async () => {
    vi.useFakeTimers();
    getMcpStatus.mockResolvedValue([{ ...healthy, state: 'recovering', tool_count: 0, tools: [], last_error: 'HTTP 503', next_retry_at: 2000000000 }]);
    render(<McpStatusPanel showToast={vi.fn()} showError={vi.fn()} />);
    await act(async () => {});
    fireEvent.click(screen.getByRole('button', { name: /^MCP / }));
    await act(async () => {});
    fireEvent.click(screen.getByRole('button', { name: /healthy/ }));
    expect(screen.getByText(/HTTP 503/)).toBeTruthy();
    expect(screen.getByText(/Next retry/)).toBeTruthy();
    const beforeRecovery = getMcpStatus.mock.calls.length;
    getMcpStatus.mockResolvedValue([healthy]);
    await act(async () => { await vi.advanceTimersByTimeAsync(3000); });
    expect(getMcpStatus.mock.calls.length).toBeGreaterThan(beforeRecovery);
    expect(screen.queryByText(/HTTP 503/)).toBeNull();
    getMcpStatus.mockResolvedValue([{ ...healthy, state: 'unauthorized', pending_oauth_url: 'https://example.com/authorize' }]);
    await act(async () => { await vi.advanceTimersByTimeAsync(3000); });
    expect(screen.getByRole('link', { name: /Sign in/ })).toHaveAttribute('href', 'https://example.com/authorize');
    getMcpStatus.mockResolvedValue([healthy]);
    await act(async () => { await vi.advanceTimersByTimeAsync(3000); });
    fireEvent.click(screen.getByRole('button', { name: /^MCP / }));
    const settled = getMcpStatus.mock.calls.length;
    await act(async () => { await vi.advanceTimersByTimeAsync(9000); });
    expect(getMcpStatus.mock.calls.length).toBeLessThanOrEqual(settled + 1);
  });

  it('reloads config from the writable empty state', async () => {
    render(<McpStatusPanel showToast={vi.fn()} showError={vi.fn()} />);

    await waitFor(() => expect(getMcpStatus).toHaveBeenCalledOnce());
    fireEvent.click(screen.getByRole('button', { name: 'Reload MCP servers' }));

    await waitFor(() => expect(reloadMcp).toHaveBeenCalledOnce());
  });

  it('shows a config error and restores the current sign-in link after a rejected reload', async () => {
    const pending = 'https://example.com/authorize';
    getMcpStatus.mockResolvedValue([{ ...healthy, state: 'unauthorized', pending_oauth_url: pending }]);
    const error = 'Invalid Phoenix TOML or mcp_servers table at config.toml:5';
    reloadMcp.mockRejectedValue(new Error(error));
    const showError = vi.fn();
    render(<McpStatusPanel showToast={vi.fn()} showError={showError} />);

    fireEvent.click(screen.getByRole('button', { name: /^MCP/ }));
    await screen.findByRole('link', { name: /Sign in/ });
    fireEvent.click(screen.getByRole('button', { name: 'Reload MCP servers' }));

    await waitFor(() => expect(showError).toHaveBeenCalledWith(error, 5000));
    expect(await screen.findByRole('link', { name: /Sign in/ })).toHaveAttribute('href', pending);
  });

  it('does not expose reload in read-only mode', async () => {
    render(<McpStatusPanel showToast={vi.fn()} showError={vi.fn()} readOnly />);

    await waitFor(() => expect(getMcpStatus).toHaveBeenCalledOnce());

    expect(screen.queryByRole('button', { name: 'Reload MCP servers' })).not.toBeInTheDocument();
  });
});

describe('MCP connection management', () => {
  const pending: McpServerStatus = {
    ...healthy, state: 'unauthorized', enabled: false,
    pending_oauth_url: 'https://provider.example/authorize?redirect_uri=http%3A%2F%2F%5B%3A%3A1%5D%3A8765%2Fcallback',
  };

  it('distinguishes an unreadable snapshot, an empty configuration, and a stale sign-in link', async () => {
    getMcpStatus.mockRejectedValue(new Error('status unavailable'));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await screen.findByText(/Could not load MCP status/);
    expect(screen.queryByText(/No MCP servers reported/)).not.toBeInTheDocument();
    const refresh = screen.getByRole('button', { name: 'Refresh status' });

    getMcpStatus.mockResolvedValue([pending]);
    fireEvent.click(refresh);
    expect(await screen.findByRole('link', { name: /Sign in to healthy/ })).toHaveAttribute('rel', 'noopener noreferrer');
    expect(screen.getByText(/browser on the computer running Phoenix/)).toBeVisible();
    expect(screen.getByText('Server disabled')).toBeVisible();

    getMcpStatus.mockRejectedValue(new Error('status unavailable'));
    fireEvent.click(refresh);
    await screen.findByText(/Could not refresh MCP status/);
    expect(screen.queryByRole('link', { name: /Sign in to healthy/ })).not.toBeInTheDocument();

    getMcpStatus.mockResolvedValue([]);
    fireEvent.click(refresh);
    expect(await screen.findByText(/No MCP servers reported/)).toBeVisible();
    expect(reloadMcp).not.toHaveBeenCalled();
  });

  it.each([
    ['failed', /check the MCP configuration.*reload configuration/i],
    ['connecting', /Connecting automatically/],
    ['recovering', /Retrying the connection automatically/],
  ] as const)('shows safe guidance for %s without echoing provider diagnostics', async (state, guidance) => {
    const secret = 'synthetic-provider-echo';
    getMcpStatus.mockResolvedValue([{ ...healthy, state, last_error: `Provider response: ${secret}` }]);
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    const row = await screen.findByRole('button', { name: /healthy.*Server enabled/ });
    if (state === 'failed') expect(screen.getByText(guidance)).toBeVisible();
    expect(screen.queryByText(secret, { exact: false })).not.toBeInTheDocument();

    fireEvent.click(row);
    expect(screen.getAllByText(guidance)).toHaveLength(state === 'failed' ? 2 : 1);
    expect(screen.queryByText(secret, { exact: false })).not.toBeInTheDocument();
  });

  it('withholds an old sign-in link while a manual refresh is pending', async () => {
    getMcpStatus.mockResolvedValue([pending]);
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    const signIn = { name: /Sign in to healthy/ };
    await screen.findByRole('link', signIn);
    let finishRefresh!: (servers: McpServerStatus[]) => void;
    getMcpStatus.mockReturnValueOnce(new Promise(resolve => { finishRefresh = resolve; }));

    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    expect(screen.getByText(/Refreshing MCP status/)).toBeVisible();
    expect(screen.queryByRole('link', signIn)).not.toBeInTheDocument();
    expect(reloadMcp).not.toHaveBeenCalled();

    await act(async () => finishRefresh([healthy]));
    expect(screen.getByText('Connected · 1 tool')).toBeVisible();
    expect(screen.queryByRole('link', signIn)).not.toBeInTheDocument();
  });

  it('does not let a superseded status read bring back a sign-in link after refresh', async () => {
    let resolveOld!: (servers: McpServerStatus[]) => void;
    getMcpStatus.mockReturnValueOnce(new Promise(resolve => { resolveOld = resolve; }));
    getMcpStatus.mockResolvedValue([{ ...healthy, enabled: false }]);
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    await screen.findByText('Connected · 1 tool');
    await act(async () => resolveOld([pending]));
    expect(screen.queryByRole('link', { name: /Sign in to healthy/ })).not.toBeInTheDocument();
    expect(screen.getByText('Connected · 1 tool')).toBeVisible();
  });

  it('keeps web sign-in links published by legacy stdio bridges', async () => {
    const bridge = { ...pending, transport: 'stdio' as const };
    getMcpStatus.mockResolvedValue([bridge]);
    render(<McpStatusPanel showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(screen.getByRole('button', { name: /^MCP/ }));
    expect(await screen.findByRole('link', { name: /Sign in to healthy/ })).toHaveAttribute('href', bridge.pending_oauth_url);
  });

  it('allows status reads but withholds the sign-in link while reload is in progress', async () => {
    getMcpStatus.mockResolvedValue([pending]);
    let finishReload!: (result: McpReloadResult) => void;
    reloadMcp.mockReturnValueOnce(new Promise(resolve => { finishReload = resolve; }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    const signIn = { name: /Sign in to healthy/ };
    await screen.findByRole('link', signIn);
    fireEvent.click(screen.getByRole('button', { name: 'Reload configuration' }));
    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    await waitFor(() => expect(getMcpStatus).toHaveBeenCalledTimes(2));
    await act(async () => {});
    expect(screen.queryByRole('link', signIn)).not.toBeInTheDocument();

    await act(async () => finishReload(emptyReload));
    expect(await screen.findByRole('link', signIn)).toBeVisible();
  });

  it('lets the owner refresh again if the status read after reload stalls', async () => {
    getMcpStatus.mockResolvedValue([pending]);
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await screen.findByRole('link', { name: /Sign in to healthy/ });
    const refresh = screen.getByRole('button', { name: 'Refresh status' });
    const reload = screen.getByRole('button', { name: 'Reload configuration' });
    getMcpStatus.mockReturnValueOnce(new Promise(() => {}));
    fireEvent.click(reload);
    await waitFor(() => expect(getMcpStatus).toHaveBeenCalledTimes(2));
    expect(refresh).toBeEnabled();
    expect(screen.getByText(/Refreshing MCP status/)).toBeVisible();
    expect(screen.queryByText(/Could not refresh MCP status/)).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: /Sign in to healthy/ })).not.toBeInTheDocument();
    getMcpStatus.mockResolvedValue([healthy]);
    fireEvent.click(refresh);
    await screen.findByText('Connected · 1 tool');
    expect(reloadMcp).toHaveBeenCalledOnce();
  });

  it('does not offer a sign-in action for an unsupported URL', async () => {
    getMcpStatus.mockResolvedValue([{ ...pending, pending_oauth_url: 'data:text/plain,not-a-provider' }]);
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    expect(await screen.findByText(/No sign-in link is available/)).toBeVisible();
    expect(screen.queryByRole('link', { name: /Sign in/ })).not.toBeInTheDocument();
  });
});

describe('ready MCP reauthorization', () => {
  const eligible: McpServerStatus = { ...healthy, auth: 'oauth', can_reauthorize: true };
  const attemptId = "fixture-attempt";
  const pending = { ...eligible, can_reauthorize: false, ready_reauthorization_attempt_id: attemptId };
  const url = 'https://provider.example/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A8765%2Fcallback';
  const start = { name: 'Sign in again to healthy' };
  const continueToProvider = { name: /Continue to provider\.example for healthy/ };
  const fetchStub = vi.fn<typeof fetch>();

  beforeEach(() => {
    getMcpStatus.mockResolvedValue([eligible]);
    fetchStub.mockReset().mockImplementation(async () => {
      getMcpStatus.mockResolvedValue([pending]);
      return Response.json({ authorization_url: url, attempt_id: attemptId });
    });
    vi.stubGlobal('fetch', fetchStub);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  const prepare = { name: 'Prepare sign-in link' };

  async function startSignIn() {
    fireEvent.click(await screen.findByRole('button', start));
    fireEvent.click(screen.getByRole('button', prepare));
  }

  it('distinguishes an expired replaceable login from an unavailable ready slot', async () => {
    getMcpStatus.mockResolvedValue([
      { ...eligible, reauthorization_login_expired: true },
      { ...healthy, name: 'unknown-grant', auth: 'oauth' },
    ]);
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    expect(await screen.findByText('The saved login expired. Sign in again to replace it.')).toBeVisible();
    expect(screen.getByRole('button', start)).toBeEnabled();
    expect(screen.queryByRole('button', { name: 'Sign in again to unknown-grant' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', start));
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(fetchStub).not.toHaveBeenCalled();
  });

  it('shows literal saved permissions only after a read, without copying them into consent', async () => {
    getMcpStatus.mockResolvedValue([{ ...eligible, fresh_permissions_predecessor: 'legacy-fixture-id' }]);
    fetchStub.mockResolvedValueOnce(Response.json({ predecessor: 'legacy-fixture-id', saved_scope_ceiling: ['read,events', 'profile'] }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    fireEvent.click(screen.getByLabelText('Use a separately reviewed permissions request'));
    expect(fetchStub).not.toHaveBeenCalled();
    const permissions = screen.getByLabelText('Provider-documented permissions');
    fireEvent.click(screen.getByRole('button', { name: 'View saved permissions' }));
    expect(await screen.findByText('read,events')).toBeVisible();
    expect(screen.getByText(/They are not a request, provider defaults, or tool approval/)).toBeVisible();
    expect(permissions).toHaveValue('');
    expect(screen.getByRole('button', prepare)).toBeDisabled();
    expect(fetchStub).toHaveBeenCalledExactlyOnceWith(
      '/api/mcp/status?fresh_scope_slot=healthy&fresh_scope_predecessor=legacy-fixture-id',
      expect.objectContaining({ cache: 'no-store' }),
    );
  });

  it('never shows a delayed scope ceiling after the predecessor changes', async () => {
    getMcpStatus.mockResolvedValue([{ ...eligible, fresh_permissions_predecessor: 'legacy-fixture-id' }]);
    let complete!: (value: Response) => void;
    fetchStub.mockReturnValueOnce(new Promise(resolve => { complete = resolve; }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    fireEvent.click(screen.getByLabelText('Use a separately reviewed permissions request'));
    fireEvent.click(screen.getByRole('button', { name: 'View saved permissions' }));
    getMcpStatus.mockResolvedValue([{ ...eligible, fresh_permissions_predecessor: 'another-fixture-id' }]);
    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    await screen.findByText(/A separately reviewed request is no longer available/);
    await act(async () => complete(Response.json({ predecessor: 'legacy-fixture-id', saved_scope_ceiling: ['old.read'] })));
    expect(screen.queryByText('old.read')).not.toBeInTheDocument();
    expect(fetchStub).toHaveBeenCalledTimes(1);
  });

  it('withholds a scope response that names a different predecessor', async () => {
    getMcpStatus.mockResolvedValue([{ ...eligible, fresh_permissions_predecessor: 'legacy-fixture-id' }]);
    fetchStub.mockResolvedValueOnce(Response.json({ predecessor: 'other', saved_scope_ceiling: ['other.read'] }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    fireEvent.click(screen.getByLabelText('Use a separately reviewed permissions request'));
    fireEvent.click(screen.getByRole('button', { name: 'View saved permissions' }));
    expect(await screen.findByText(/Saved permissions aren’t available/)).toBeVisible();
    expect(screen.queryByText('other.read')).not.toBeInTheDocument();
    expect(screen.getByLabelText('Provider-documented permissions')).toHaveValue('');
  });

  it('requires explicit reviewed permissions and refuses without opening a link or retrying', async () => {
    getMcpStatus.mockResolvedValue([{ ...eligible, fresh_permissions_predecessor: "legacy-fixture-id" }]);
    fetchStub.mockResolvedValueOnce(Response.json({ error: 'fresh_request_not_within_saved_ceiling' }, { status: 409 }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    fireEvent.click(screen.getByLabelText('Use a separately reviewed permissions request'));
    expect(screen.getByRole('button', prepare)).toBeDisabled();
    expect(fetchStub).not.toHaveBeenCalled();
    fireEvent.change(screen.getByLabelText('Provider-documented permissions'), { target: { value: 'read,events read' } });
    fireEvent.click(screen.getByRole('button', prepare));
    expect(await screen.findByText(/These permissions don’t fit the saved login/)).toBeVisible();
    expect(fetchStub).toHaveBeenCalledExactlyOnceWith('/api/mcp/servers/healthy/reauthorize', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ fresh_permissions: 'read,events read', fresh_predecessor: 'legacy-fixture-id' }),
    }));
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
  });

  it('closes a fresh request when direct owner capability disappears, without falling back', async () => {
    getMcpStatus.mockResolvedValue([{ ...eligible, fresh_permissions_predecessor: "legacy-fixture-id" }]);
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    fireEvent.click(screen.getByLabelText('Use a separately reviewed permissions request'));
    fireEvent.change(screen.getByLabelText('Provider-documented permissions'), { target: { value: 'read' } });
    getMcpStatus.mockResolvedValue([eligible]);
    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    expect(await screen.findByText(/A separately reviewed request is no longer available/)).toBeVisible();
    expect(screen.queryByLabelText('Provider-documented permissions')).not.toBeInTheDocument();
    expect(fetchStub).not.toHaveBeenCalled();
  });

  it('does not offer fresh permissions without the direct owner capability', async () => {
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    expect(screen.queryByLabelText('Use a separately reviewed permissions request')).not.toBeInTheDocument();
    expect(screen.getByRole('button', prepare)).toBeEnabled();
  });

  it('explains what preparing the link does; cancellation sends nothing', async () => {
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    const confirmation = screen.getByRole('group', { name: 'Prepare sign-in for healthy' });
    expect(confirmation).toHaveFocus();
    expect(confirmation).toHaveAccessibleDescription(
      /only prepares a link.*provider’s site.*intended account.*provider may revoke.*even if you cancel.*can’t restore.*approvals.*stop working.*approve access again/,
    );
    expect(screen.getByRole('button', prepare)).toBeEnabled();
    expect(fetchStub).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.getByRole('button', start)).toBeEnabled();
    expect(screen.getByRole('button', start)).toHaveFocus();
    expect(fetchStub).not.toHaveBeenCalled();
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
  });

  it('withdraws the confirmation if another attempt starts before preparation', async () => {
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    let finishStatus!: (servers: McpServerStatus[]) => void;
    getMcpStatus.mockReturnValueOnce(new Promise(resolve => { finishStatus = resolve; }));
    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    expect(screen.getByRole('button', prepare)).toBeDisabled();
    await act(async () => finishStatus([pending]));
    expect(screen.queryByRole('button', prepare)).not.toBeInTheDocument();
    expect(screen.getByText(/This tab doesn’t have the sign-in link/)).toBeVisible();
    expect(fetchStub).not.toHaveBeenCalled();
  });

  it('keeps focus in the row if a status retry replaces the confirmation with a pending notice', async () => {
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    getMcpStatus.mockRejectedValueOnce(new Error('status unavailable'));
    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    const check = await screen.findByRole('button', { name: 'Check sign-in status' });
    check.focus();
    getMcpStatus.mockResolvedValue([pending]);
    fireEvent.click(check);
    expect(await screen.findByText(/This tab doesn’t have the sign-in link/)).toHaveFocus();
    expect(fetchStub).not.toHaveBeenCalled();
  });

  it.each([
    { mode: 'read-only settings', management: true, readOnly: true, server: eligible },
    { mode: 'failed slot', management: true, server: { ...eligible, state: 'failed' as const } },
    { mode: 'disabled slot', management: true, server: { ...eligible, enabled: false } },
    { mode: 'ineligible ready slot', management: true, server: pending },
    { mode: 'conversation sidebar', management: false, server: eligible },
  ])('does not offer an action for $mode', async ({ server, management, readOnly }) => {
    getMcpStatus.mockResolvedValue([server]);
    render(<McpStatusPanel management={management} readOnly={readOnly ?? false} showToast={vi.fn()} showError={vi.fn()} />);
    if (!management) fireEvent.click(screen.getByRole('button', { name: /^MCP/ }));
    await screen.findByRole('button', { name: /healthy/ });
    expect(screen.queryByRole('button', start)).not.toBeInTheDocument();
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    expect(fetchStub).not.toHaveBeenCalled();
  });

  it('explains a missing link after leaving and returning to Settings', async () => {
    const calendar = { ...eligible, name: 'datadog-google-calendar', tool_count: 27 };
    const pendingCalendar = { ...calendar, can_reauthorize: false, ready_reauthorization_attempt_id: attemptId };
    getMcpStatus.mockResolvedValue([calendar]);
    let finishStart!: (response: Response) => void;
    fetchStub.mockReturnValueOnce(new Promise(resolve => { finishStart = resolve; }));
    const firstPage = render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Sign in again to datadog-google-calendar' }));
    fireEvent.click(screen.getByRole('button', prepare));
    firstPage.unmount();

    getMcpStatus.mockResolvedValue([pendingCalendar]);
    await act(async () => finishStart(Response.json({ authorization_url: url, attempt_id: attemptId })));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    expect(await screen.findByText('Connected · 27 tools')).toBeVisible();
    expect(await screen.findByText(/This tab doesn’t have the sign-in link/)).toBeVisible();
    expect(screen.queryByRole('link', { name: /continue/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /sign in again/i })).not.toBeInTheDocument();

    getMcpStatus.mockResolvedValue([calendar]);
    fireEvent.click(screen.getByRole('button', { name: 'Check sign-in status' }));
    expect(await screen.findByRole('button', { name: 'Sign in again to datadog-google-calendar' })).toBeEnabled();
    expect(fetchStub).toHaveBeenCalledTimes(1);
  });

  it('reports when an attempt without a local link is no longer pending', async () => {
    getMcpStatus.mockResolvedValue([pending]);
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    const check = await screen.findByRole('button', { name: 'Check sign-in status' });
    check.focus();
    getMcpStatus.mockResolvedValue([{ ...healthy, auth: 'oauth' }]);
    fireEvent.click(check);
    const result = await screen.findByText('Sign-in is no longer pending. Check the provider tab for the result.');
    expect(result).toHaveFocus();
    expect(screen.getByText('Connected · 1 tool')).toBeVisible();
    expect(fetchStub).not.toHaveBeenCalled();
  });

  it('reports expiry after the start response was lost without starting again', async () => {
    fetchStub.mockImplementationOnce(async () => {
      getMcpStatus.mockResolvedValue([pending]);
      throw new Error('lost response');
    });
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await startSignIn();
    await screen.findByText(/This tab doesn’t have the sign-in link/);
    getMcpStatus.mockResolvedValue([eligible]);
    fireEvent.click(screen.getByRole('button', { name: 'Check sign-in status' }));
    expect(await screen.findByText('Sign-in ended without replacing the current login.')).toBeVisible();
    expect(screen.getByRole('button', start)).toBeEnabled();
    expect(fetchStub).toHaveBeenCalledTimes(1);
  });

  it('keeps the next status step visible when confirming the link fails', async () => {
    fetchStub.mockImplementationOnce(async () => {
      getMcpStatus.mockRejectedValueOnce(new Error('status unavailable'));
      return Response.json({ authorization_url: url, attempt_id: attemptId });
    });
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await startSignIn();
    expect(await screen.findByText(/Couldn’t check this sign-in/)).toBeVisible();
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    getMcpStatus.mockResolvedValue([pending]);
    fireEvent.click(screen.getByRole('button', { name: 'Check sign-in status' }));
    expect(await screen.findByRole('link', continueToProvider)).toHaveAttribute('href', url);
    expect(fetchStub).toHaveBeenCalledTimes(1);
  });

  it('offers one safe provider link while ready, without a second start action', async () => {
    let finishStart!: (response: Response) => void;
    fetchStub.mockReturnValueOnce(new Promise(resolve => { finishStart = resolve; }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    fireEvent.click(await screen.findByRole('button', start));
    const prepareButton = screen.getByRole('button', prepare);
    prepareButton.focus();
    fireEvent.click(prepareButton);
    expect(screen.getByText('Preparing the sign-in link…')).toHaveFocus();
    expect(screen.queryByRole('button', start)).not.toBeInTheDocument();
    expect(fetchStub).toHaveBeenCalledExactlyOnceWith('/api/mcp/servers/healthy/reauthorize', { method: 'POST', cache: 'no-store' });

    const refresh = screen.getByRole('button', { name: 'Refresh status' });
    getMcpStatus.mockResolvedValue([pending]);
    fireEvent.click(refresh);
    await screen.findByText('Connected · 1 tool');
    await act(async () => finishStart(Response.json({ authorization_url: url, attempt_id: attemptId })));
    const link = await screen.findByRole('link', continueToProvider);
    expect(link).toHaveAttribute('href', url);
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    expect(screen.getByText(/browser on the computer running Phoenix/)).toBeVisible();
    expect(screen.getByText('Connected · 1 tool')).toBeVisible();
    expect(screen.queryByRole('button', start)).not.toBeInTheDocument();

    getMcpStatus.mockRejectedValueOnce(new Error('status unavailable'));
    fireEvent.click(refresh);
    await screen.findByText(/Could not refresh MCP status/);
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    fireEvent.click(refresh);
    expect(await screen.findByRole('link', continueToProvider)).toHaveAttribute('href', url);

    getMcpStatus.mockResolvedValue([eligible]);
    fireEvent.click(refresh);
    expect(await screen.findByRole('button', start)).toBeEnabled();
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    expect(fetchStub).toHaveBeenCalledOnce();
  });

  it.each(['matches', 'ended', 'changed'] as const)('keeps an unavailable attempt private and revalidates only its slot when status %s', async outcome => {
    const other = { ...eligible, name: 'other-slot' };
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await startSignIn();
    expect(await screen.findByRole('link', continueToProvider)).toHaveAttribute('href', url);

    getMcpStatus.mockResolvedValue([
      { ...healthy, auth: 'oauth', ready_reauthorization_status: 'unavailable' }, other,
    ]);
    const refresh = screen.getByRole('button', { name: 'Refresh status' });
    fireEvent.click(refresh);
    const check = await screen.findByRole('button', { name: 'Check sign-in status' });
    expect(screen.getByText(/Check status to recover the link/)).toBeVisible();
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', start)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Sign in again to other-slot' })).toBeEnabled();

    const latest: McpServerStatus = outcome === 'ended'
      ? { ...eligible, ready_reauthorization_status: 'no_pending_attempt' }
      : { ...pending, ready_reauthorization_status: 'pending', ready_reauthorization_attempt_id: outcome === 'changed' ? 'another-attempt' : attemptId };
    getMcpStatus.mockResolvedValue([latest, other]);
    fireEvent.click(check);
    if (outcome === 'matches') {
      expect(await screen.findByRole('link', continueToProvider)).toHaveAttribute('href', url);
    } else {
      await screen.findByText(outcome === 'ended' ? /Sign-in ended/ : /This tab doesn’t have the sign-in link/);
      expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    }
    expect(fetchStub).toHaveBeenCalledOnce();
  });

  it.each([['success', { ...healthy, auth: 'oauth' as const }], ['another tab starts', { ...pending, ready_reauthorization_attempt_id: 'another-attempt' }]])('retires its consent link when %s even if the row stays ready', async (_case, latest) => {
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await startSignIn();
    await screen.findByRole('link', continueToProvider);
    const refresh = screen.getByRole('button', { name: 'Refresh status' });
    getMcpStatus.mockResolvedValue([pending]);
    fireEvent.click(refresh);
    await screen.findByRole('link', continueToProvider);
    getMcpStatus.mockResolvedValue([latest]);
    fireEvent.click(refresh);
    await waitFor(() => expect(getMcpStatus).toHaveBeenCalledTimes(4));
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', start)).not.toBeInTheDocument();
    expect(screen.getByText('ready_reauthorization_attempt_id' in latest ? /This tab doesn’t have/ : /Check the provider tab for the result/)).toBeVisible();
    expect(screen.getByText('Connected · 1 tool')).toBeVisible();
  });

  it('shows the provider-tab step, then explains when the old login is still eligible', async () => {
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await startSignIn();
    const link = await screen.findByRole('link', continueToProvider);
    link.addEventListener('click', event => event.preventDefault(), { once: true });
    fireEvent.click(link);
    expect(screen.getByText('Finish in the provider.example tab, then return here.')).toBeVisible();
    const reopen = { name: /Reopen provider\.example for healthy/ };
    expect(screen.getByRole('link', reopen)).toHaveAttribute('href', url);
    getMcpStatus.mockRejectedValueOnce(new Error('status unavailable'));
    fireEvent.click(screen.getByRole('button', { name: 'Check sign-in status' }));
    expect(await screen.findByText(/Couldn’t check this sign-in/)).toBeVisible();
    expect(screen.queryByRole('link', reopen)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Check sign-in status' }));
    expect(await screen.findByRole('link', reopen)).toHaveAttribute('href', url);
    getMcpStatus.mockResolvedValue([eligible]);
    fireEvent.click(screen.getByRole('button', { name: 'Check sign-in status' }));
    expect(await screen.findByText('Sign-in ended without replacing the current login.')).toBeVisible();
    expect(screen.getByRole('button', start)).toBeEnabled();
    expect(fetchStub).toHaveBeenCalledTimes(1);
  });

  it('does not offer consent until a status request after the POST confirms its receipt', async () => {
    let finishStart!: (response: Response) => void;
    let finishStatus!: (servers: McpServerStatus[]) => void;
    fetchStub.mockReturnValueOnce(new Promise(resolve => { finishStart = resolve; }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await startSignIn();
    getMcpStatus.mockResolvedValueOnce([{ ...pending, ready_reauthorization_attempt_id: 'previous-attempt' }]);
    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    await screen.findByText('Connected · 1 tool');
    getMcpStatus.mockReturnValueOnce(new Promise(resolve => { finishStatus = resolve; }));
    await act(async () => finishStart(Response.json({ authorization_url: url, attempt_id: attemptId })));
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    await act(async () => finishStatus([pending]));
    expect(screen.getByRole('link', continueToProvider)).toHaveAttribute('href', url);
  });

  it('does not offer a delayed link once status identifies another attempt', async () => {
    let finishStart!: (response: Response) => void;
    fetchStub.mockReturnValueOnce(new Promise(resolve => { finishStart = resolve; }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await startSignIn();
    getMcpStatus.mockResolvedValue([{ ...pending, ready_reauthorization_attempt_id: 'another-attempt' }]);
    fireEvent.click(screen.getByRole('button', { name: 'Refresh status' }));
    await waitFor(() => expect(getMcpStatus).toHaveBeenCalledTimes(2));
    await act(async () => finishStart(Response.json({ authorization_url: url, attempt_id: attemptId })));
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
  });

  it('discards a late response if the row stopped serving and came back', async () => {
    let finishStart!: (response: Response) => void;
    fetchStub.mockReturnValueOnce(new Promise(resolve => { finishStart = resolve; }));
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await startSignIn();
    const refresh = screen.getByRole('button', { name: 'Refresh status' });
    getMcpStatus.mockResolvedValue([{ ...eligible, state: 'failed' }]);
    fireEvent.click(refresh);
    await screen.findByText(/Could not connect/);
    getMcpStatus.mockResolvedValue([eligible]);
    fireEvent.click(refresh);
    await screen.findByRole('button', start);
    await act(async () => finishStart(Response.json({ authorization_url: url, attempt_id: attemptId })));
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
  });

  it('expires the link locally when a ready ineligible row provides no completion signal', async () => {
    vi.useFakeTimers();
    render(<McpStatusPanel management showToast={vi.fn()} showError={vi.fn()} />);
    await act(async () => {});
    fireEvent.click(screen.getByRole('button', start));
    fireEvent.click(screen.getByRole('button', prepare));
    await act(async () => {});
    getMcpStatus.mockResolvedValue([pending]);
    await act(async () => { await vi.advanceTimersByTimeAsync(25 * 60 * 1000 - 1); });
    expect(screen.getByRole('link', continueToProvider)).toBeVisible();
    await act(async () => { await vi.advanceTimersByTimeAsync(1); });
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', start)).not.toBeInTheDocument();
  });

  it('explains a provider scope conflict without opening a consent link', async () => {
    fetchStub.mockResolvedValueOnce(Response.json({ error: 'provider_scope_conflict' }, { status: 409 }));
    render(<MemoryRouter><McpConnectionsPage /></MemoryRouter>);
    await startSignIn();
    expect(await screen.findByText(/Phoenix didn’t replace your login/)).toBeVisible();
    const error = await screen.findByText(/healthy.*provider’s link already specifies access scopes/);
    expect(error.closest('.toast--error')).toBeVisible();
    expect(error.closest('[aria-live="polite"]')).not.toBeNull();
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
    const check = screen.getByRole('button', { name: 'Check sign-in status' });
    check.focus();
    fireEvent.click(check);
    expect(await screen.findByText('Sign-in ended without replacing the current login.')).toHaveFocus();
    expect(screen.getByRole('button', start)).toBeEnabled();
    expect(fetchStub).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['non-web URL', 'javascript:alert(1)'],
    ['URL with user info', 'https://user:password@provider.example/authorize'],
    ['non-string URL', { href: url }],
  ])('withholds a malformed provider link (%s)', async (_description, authorizationUrl) => {
    fetchStub.mockImplementationOnce(async () => Response.json({ authorization_url: authorizationUrl, attempt_id: attemptId }));
    const showError = vi.fn();
    render(<McpStatusPanel management showToast={vi.fn()} showError={showError} />);
    await startSignIn();
    expect(await screen.findByText(/Check whether a sign-in is already pending/)).toBeVisible();
    expect(showError).toHaveBeenCalledWith('Couldn’t get a sign-in link for healthy.', 5000);
    expect(screen.queryByRole('link', continueToProvider)).not.toBeInTheDocument();
  });
});
