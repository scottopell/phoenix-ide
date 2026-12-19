import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { api, type McpReloadResult, type McpServerStatus } from '../api';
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
