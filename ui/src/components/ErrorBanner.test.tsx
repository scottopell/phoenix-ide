import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { ErrorBanner } from './ErrorBanner';
import { getErrorPresentation } from '../errorPresentation';
import { NotFoundError } from '../api';

vi.mock('../codexQuota', () => ({
  useCodexQuota: () => null,
}));

const { checkPlanConnectivity } = vi.hoisted(() => ({ checkPlanConnectivity: vi.fn() }));

vi.mock('../api', () => ({
  NotFoundError: class NotFoundError extends Error {},
  api: { codexResetCredits: async () => ({ type: 'signed_out' }), checkPlanConnectivity },
  credentialHelperRunUrl: (plan?: string | null) =>
    plan ? `/api/credential-helper/run?plan=${encodeURIComponent(plan)}` : '/api/credential-helper/run',
}));

vi.mock('../modelsPoller', () => ({
  refreshModels: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('./CodexLoginPanel', () => ({
  CodexLoginPanel: ({ onDismiss, onSignedIn }: { onDismiss: () => void; onSignedIn?: () => void }) => (
    <>
      <button onClick={onDismiss}>Close test sign-in</button>
      <button onClick={() => onSignedIn?.()}>Finish test sign-in</button>
    </>
  ),
}));

describe('ErrorBanner', () => {
  it('shows retry/continue affordance for auth errors', () => {
    const onRetry = vi.fn();
    render(
      <ErrorBanner
        message="Authentication failed"
        error={getErrorPresentation('auth')}
        onRetry={onRetry}
        onDismiss={vi.fn()}
      />,
    );

    const retry = screen.getByRole('button', { name: /retry.*continue/i });
    fireEvent.click(retry);
    expect(onRetry).toHaveBeenCalledOnce();
    expect(screen.queryByText(/start a new conversation/i)).not.toBeInTheDocument();
  });

  it('shows retry/continue affordance for usage limits (window resets on a clock boundary)', () => {
    const onRetry = vi.fn();
    render(
      <ErrorBanner
        message="You've hit your usage limit. Try again later."
        error={getErrorPresentation('usage_limit_reached')}
        onRetry={onRetry}
        onDismiss={vi.fn()}
      />,
    );

    const retry = screen.getByRole('button', { name: /retry.*continue/i });
    fireEvent.click(retry);
    expect(onRetry).toHaveBeenCalledOnce();
    expect(screen.queryByText(/start a new conversation/i)).not.toBeInTheDocument();
  });

  it('offers neither Retry nor Dismiss for a non-resumable error', () => {
    render(
      <ErrorBanner
        message="Content filtered"
        error={getErrorPresentation('content_filter')}
        onRetry={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.queryByRole('button', { name: /retry.*continue/i })).not.toBeInTheDocument();
    // Dismiss -> Idle would reopen the resume path the policy denies, so it is
    // not offered for non-resumable errors.
    expect(screen.queryByRole('button', { name: /dismiss/i })).not.toBeInTheDocument();
    expect(screen.getByText(/start a new conversation/i)).toBeInTheDocument();
  });

  it('preserves the provider rejection and offers manual retry or dismiss', () => {
    const message = 'Bad request (400): The access_programs parameter is not enabled for this organization.';
    const onRetry = vi.fn();
    const onDismiss = vi.fn();
    const error = getErrorPresentation('invalid_request');
    expect(error?.can_auto_retry).toBe(false);
    render(<ErrorBanner message={message} error={error} onRetry={onRetry} onDismiss={onDismiss} />);

    expect(screen.getByText(message)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /retry.*continue/i }));
    expect(onRetry).toHaveBeenCalledOnce();
    fireEvent.click(screen.getByRole('button', { name: /dismiss/i }));
    expect(onDismiss).toHaveBeenCalledOnce();
    expect(screen.queryByText(/start a new conversation/i)).not.toBeInTheDocument();
  });

  it('explains prompt rejection and keeps in-conversation recovery available', () => {
    render(
      <ErrorBanner
        message="invalid_prompt: policy rejected the assembled prompt"
        error={getErrorPresentation('prompt_rejected')}
        onRetry={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByText('Prompt rejected')).toBeInTheDocument();
    expect(screen.getByText(/revise your next message/i)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /retry.*continue/i })).toBeInTheDocument();
    expect(screen.queryByText(/start a new conversation/i)).not.toBeInTheDocument();
  });

  it('still shows retry/continue affordance for transient errors', () => {
    render(
      <ErrorBanner
        message="Server error"
        error={getErrorPresentation('server_error')}
        onRetry={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByRole('button', { name: /retry.*continue/i })).toBeInTheDocument();
  });

  it('offers a same-model plan switch for quota, rate-limit and auth errors', () => {
    const onSwitch = vi.fn<(plan: string) => Promise<void>>().mockResolvedValue(undefined);
    const { unmount } = render(
      <ErrorBanner
        message="Rate limited"
        error={getErrorPresentation('rate_limit')}
        onRetry={vi.fn()}
        onDismiss={vi.fn()}
        planSwitch={{ plans: ['openai'], onSwitch }}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Switch to openai' }));
    expect(onSwitch).toHaveBeenCalledExactlyOnceWith('openai');
    unmount();

    render(
      <ErrorBanner
        message="Network down"
        error={getErrorPresentation('network')}
        onRetry={vi.fn()}
        onDismiss={vi.fn()}
        planSwitch={{ plans: ['openai'], onSwitch }}
      />,
    );
    expect(screen.queryByRole('button', { name: /switch to/i })).not.toBeInTheDocument();
  });

  it('names an unreachable access plan, keeps manual retry and offers a plan switch', () => {
    const onRetry = vi.fn();
    const onSwitch = vi.fn<(plan: string) => Promise<void>>().mockResolvedValue(undefined);
    render(
      <ErrorBanner
        message={"Connect the VPN.\n\nConnectivity check: command exited with status 1"}
        error={getErrorPresentation('connectivity_unavailable')}
        onRetry={onRetry}
        onDismiss={vi.fn()}
        planSwitch={{ plans: ['openai'], onSwitch }}
      />,
    );
    expect(screen.getByText("Can't reach access plan")).toBeInTheDocument();
    expect(screen.getByText(/Connect the VPN\./)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /retry.*continue/i }));
    expect(onRetry).toHaveBeenCalledOnce();
    fireEvent.click(screen.getByRole('button', { name: 'Switch to openai' }));
    expect(onSwitch).toHaveBeenCalledExactlyOnceWith('openai');
  });

  it('opens Codex sign-in for the pinned plan and waits for an explicit retry or switch', async () => {
    const onRetry = vi.fn();
    const onSwitch = vi.fn<(plan: string) => Promise<void>>().mockResolvedValue(undefined);
    render(
      <ErrorBanner
        message="Authentication failed: Your token expired."
        error={getErrorPresentation('auth')}
        accessPlan={{ name: 'personal', authKind: 'codex_oauth' }}
        planSwitch={{ plans: ['work', 'api'], onSwitch }}
        onRetry={onRetry}
        onDismiss={vi.fn()}
      />,
    );
    expect(screen.getByText('personal')).toBeVisible();
    const signIn = screen.getByRole('button', { name: 'Sign in with Codex' });
    fireEvent.click(signIn);
    expect(screen.getByRole('region', { name: 'Sign in for personal' })).toHaveFocus();
    fireEvent.click(await screen.findByRole('button', { name: 'Close test sign-in' }));
    expect(signIn).toHaveFocus();
    expect(onRetry).not.toHaveBeenCalled();
    expect(onSwitch).not.toHaveBeenCalled();

    fireEvent.click(screen.getByText('Switch access plan'));
    fireEvent.click(screen.getByRole('button', { name: 'Switch to api' }));
    expect(onSwitch).toHaveBeenCalledExactlyOnceWith('api');
    expect(onRetry).not.toHaveBeenCalled();
  });
});

class FakeStream extends EventTarget {
  static streams: FakeStream[] = [];
  close = vi.fn();
  onerror: (() => void) | null = null;

  constructor(readonly url: string) {
    super();
    FakeStream.streams.push(this);
  }

  emit(data: object) {
    act(() => {
      this.dispatchEvent(new MessageEvent('message', { data: JSON.stringify(data) }));
    });
  }
}

function renderAuthBanner(
  authKind: 'codex_oauth' | 'helper',
  overrides: { userActionSeq?: { current: number }; onSwitch?: (plan: string) => Promise<void> } = {},
) {
  const onRetry = vi.fn();
  const onDismiss = vi.fn();
  render(
    <ErrorBanner
      message="Authentication failed: token rejected"
      error={getErrorPresentation('auth')}
      accessPlan={{ name: 'gateway', authKind }}
      planSwitch={{ plans: ['openai'], onSwitch: overrides.onSwitch ?? vi.fn().mockResolvedValue(undefined) }}
      userActionSeq={overrides.userActionSeq}
      onRetry={onRetry}
      onDismiss={onDismiss}
    />,
  );
  return { onRetry, onDismiss };
}

describe('ErrorBanner sign-in recovery', () => {
  beforeEach(() => {
    FakeStream.streams = [];
    vi.stubGlobal('EventSource', FakeStream);
  });
  afterEach(() => vi.unstubAllGlobals());

  async function openHelper() {
    fireEvent.click(screen.getByRole('button', { name: 'Run sign-in helper' }));
    expect(screen.getByText('Continues automatically after sign-in.')).toBeInTheDocument();
    await screen.findByText(/Connecting/);
    return FakeStream.streams[0]!;
  }

  it('resumes exactly once when the sign-in helper completes', async () => {
    const { onRetry } = renderAuthBanner('helper');
    const stream = await openHelper();
    expect(stream.url).toContain('plan=gateway');
    stream.emit({ type: 'complete' });
    stream.emit({ type: 'complete' });
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it('resumes exactly once when Codex sign-in succeeds', async () => {
    const { onRetry } = renderAuthBanner('codex_oauth');
    fireEvent.click(screen.getByRole('button', { name: 'Sign in with Codex' }));
    const finish = await screen.findByRole('button', { name: 'Finish test sign-in' });
    fireEvent.click(finish);
    fireEvent.click(finish);
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it('does not resume when the helper fails', async () => {
    const { onRetry } = renderAuthBanner('helper');
    const stream = await openHelper();
    stream.emit({ type: 'error', exit_code: 1, stderr: 'x', connectivity_message: 'Connect the VPN.' });
    expect(onRetry).not.toHaveBeenCalled();
  });

  it('does not resume after the sign-in panel is closed', async () => {
    const { onRetry } = renderAuthBanner('codex_oauth');
    fireEvent.click(screen.getByRole('button', { name: 'Sign in with Codex' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Close test sign-in' }));
    expect(screen.queryByRole('button', { name: 'Finish test sign-in' })).not.toBeInTheDocument();
    expect(onRetry).not.toHaveBeenCalled();
  });

  it.each([
    ['Retry', () => fireEvent.click(screen.getByRole('button', { name: /retry.*continue/i }))],
    ['Dismiss', () => fireEvent.click(screen.getByRole('button', { name: 'Dismiss' }))],
    ['a plan switch', () => fireEvent.click(screen.getByRole('button', { name: 'Switch to openai' }))],
    ['a user send', (seq: { current: number }) => { seq.current += 1; }],
  ])('does not resume on helper success after %s', async (_label, act_) => {
    const seq = { current: 0 };
    const onSwitch = vi.fn<(plan: string) => Promise<void>>(() => new Promise(() => {}));
    const { onRetry, onDismiss } = renderAuthBanner('helper', { userActionSeq: seq, onSwitch });
    const stream = await openHelper();
    act_(seq);
    const retriesBefore = onRetry.mock.calls.length;
    stream.emit({ type: 'complete' });
    expect(onRetry.mock.calls.length).toBe(retriesBefore);
    expect(onRetry.mock.calls.length + onDismiss.mock.calls.length + onSwitch.mock.calls.length).toBe(_label === 'a user send' ? 0 : 1);
  });
});

describe('ErrorBanner connectivity re-check', () => {
  let hasFocus: ReturnType<typeof vi.spyOn>;
  beforeEach(() => {
    vi.useFakeTimers();
    checkPlanConnectivity.mockReset();
    hasFocus = vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  });
  afterEach(() => {
    hasFocus.mockRestore();
    vi.useRealTimers();
  });

  function renderConnectivityBanner(userActionSeq?: { current: number }) {
    const onRetry = vi.fn();
    const onDismiss = vi.fn();
    render(
      <ErrorBanner
        message="Connect the VPN."
        error={getErrorPresentation('connectivity_unavailable')}
        accessPlan={{ name: 'gateway', authKind: 'helper' }}
        userActionSeq={userActionSeq}
        onRetry={onRetry}
        onDismiss={onDismiss}
      />,
    );
    return { onRetry, onDismiss };
  }

  const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

  it('offers a check and resumes once when the plan is reachable', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'reachable' });
    const { onRetry } = renderConnectivityBanner();
    expect(screen.getByText("Can't reach access plan")).toBeInTheDocument();
    expect(screen.getByText('… Checking again every 5s')).toBeInTheDocument();
    hasFocus.mockReturnValue(false);
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Check connection & retry' }));
    });
    expect(checkPlanConnectivity).toHaveBeenCalledExactlyOnceWith('gateway');
    expect(onRetry).toHaveBeenCalledOnce();
    await advance(5_000);
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it('reports a failed check inline', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'unreachable', message: 'VPN down' });
    const { onRetry } = renderConnectivityBanner();
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Check connection & retry' }));
    });
    expect(screen.getByText(/Still unreachable · checked \d\d:\d\d:\d\d/)).toBeInTheDocument();
    expect(onRetry).not.toHaveBeenCalled();
  });

  it('resumes from a background check when the window has focus', async () => {
    checkPlanConnectivity
      .mockResolvedValueOnce({ status: 'unreachable', message: 'VPN down' })
      .mockResolvedValueOnce({ status: 'reachable' });
    const { onRetry } = renderConnectivityBanner();
    await advance(4_999);
    expect(checkPlanConnectivity).not.toHaveBeenCalled();
    await advance(1);
    expect(checkPlanConnectivity).toHaveBeenCalledOnce();
    expect(onRetry).not.toHaveBeenCalled();
    await advance(5_000);
    expect(onRetry).toHaveBeenCalledOnce();
    await advance(20_000);
    expect(checkPlanConnectivity).toHaveBeenCalledTimes(2);
  });

  it('waits for window focus before resuming from a background check', async () => {
    hasFocus.mockReturnValue(false);
    checkPlanConnectivity.mockResolvedValue({ status: 'reachable' });
    const { onRetry } = renderConnectivityBanner();
    await advance(5_000);
    expect(screen.getByText(/Connection restored/)).toBeInTheDocument();
    expect(onRetry).not.toHaveBeenCalled();
    act(() => { window.dispatchEvent(new Event('focus')); });
    act(() => { window.dispatchEvent(new Event('focus')); });
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it('does not resume on focus after the user retried', async () => {
    hasFocus.mockReturnValue(false);
    checkPlanConnectivity.mockResolvedValue({ status: 'reachable' });
    const { onRetry, onDismiss } = renderConnectivityBanner();
    await advance(5_000);
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    act(() => { window.dispatchEvent(new Event('focus')); });
    expect(onDismiss).toHaveBeenCalledOnce();
    expect(onRetry).not.toHaveBeenCalled();
  });

  it('stops checking once the user acts elsewhere', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'unreachable', message: 'VPN down' });
    const seq = { current: 0 };
    const { onRetry } = renderConnectivityBanner(seq);
    await advance(5_000);
    expect(checkPlanConnectivity).toHaveBeenCalledOnce();
    seq.current += 1;
    checkPlanConnectivity.mockResolvedValue({ status: 'reachable' });
    await advance(60_000);
    expect(checkPlanConnectivity).toHaveBeenCalledOnce();
    expect(onRetry).not.toHaveBeenCalled();
  });

  it('stops checking after 10 minutes', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'unreachable', message: 'VPN down' });
    renderConnectivityBanner();
    await advance(10 * 60_000);
    expect(checkPlanConnectivity).toHaveBeenCalledTimes(120);
    expect(screen.getByText('Stopped checking automatically')).toBeInTheDocument();
    await advance(60_000);
    expect(checkPlanConnectivity).toHaveBeenCalledTimes(120);
  });

  it('stops checking when the plan has no connectivity check', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'not_configured' });
    const { onRetry } = renderConnectivityBanner();
    await advance(5_000);
    expect(screen.queryByText('… Checking again every 5s')).not.toBeInTheDocument();
    await advance(60_000);
    expect(checkPlanConnectivity).toHaveBeenCalledOnce();
    expect(onRetry).not.toHaveBeenCalled();
  });

  it('does not resume when the banner unmounts during a manual check', async () => {
    let resolveCheck: (value: { status: 'reachable' }) => void = () => {};
    checkPlanConnectivity.mockReturnValue(new Promise((resolve) => { resolveCheck = resolve; }));
    const onRetry = vi.fn();
    const { unmount } = render(
      <ErrorBanner
        message="Connect the VPN."
        error={getErrorPresentation('connectivity_unavailable')}
        accessPlan={{ name: 'gateway', authKind: 'helper' }}
        onRetry={onRetry}
        onDismiss={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Check connection & retry' }));
    unmount();
    await act(async () => { resolveCheck({ status: 'reachable' }); });
    expect(onRetry).not.toHaveBeenCalled();
  });

  it('drops a manual check result after the user dismisses or sends meanwhile', async () => {
    for (const act_ of ['dismiss', 'send'] as const) {
      let resolveCheck: (value: { status: 'reachable' }) => void = () => {};
      checkPlanConnectivity.mockReturnValue(new Promise((resolve) => { resolveCheck = resolve; }));
      const seq = { current: 0 };
      const { onRetry, onDismiss } = renderConnectivityBanner(seq);
      fireEvent.click(screen.getByRole('button', { name: 'Check connection & retry' }));
      if (act_ === 'dismiss') fireEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
      else seq.current += 1;
      await act(async () => { resolveCheck({ status: 'reachable' }); });
      expect(onRetry).not.toHaveBeenCalled();
      if (act_ === 'dismiss') expect(onDismiss).toHaveBeenCalledOnce();
      cleanup();
    }
  });

  it('a manual check still retries after a plan switch that failed', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'reachable' });
    const onRetry = vi.fn();
    const onSwitch = vi.fn<(plan: string) => Promise<void>>().mockRejectedValue(new Error('nope'));
    render(
      <ErrorBanner
        message="Connect the VPN."
        error={getErrorPresentation('connectivity_unavailable')}
        accessPlan={{ name: 'gateway', authKind: 'env' }}
        planSwitch={{ plans: ['direct'], onSwitch }}
        onRetry={onRetry}
        onDismiss={vi.fn()}
      />,
    );
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Switch to direct' })); });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Check connection & retry' }));
    });
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it('a manual check does not send a second retry after an automatic resume', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'reachable' });
    const { onRetry } = renderConnectivityBanner();
    await advance(5_000);
    expect(onRetry).toHaveBeenCalledOnce();
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Check connection & retry' }));
    });
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it('a manual check reports reachability instead of retrying twice', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'reachable' });
    const { onRetry } = renderConnectivityBanner();
    fireEvent.click(screen.getByRole('button', { name: /Retry — sends/ }));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Check connection & retry' }));
    });
    expect(onRetry).toHaveBeenCalledOnce();
    expect(screen.getByText(/Reachable · use Retry/)).toBeInTheDocument();
    expect(screen.getByText('Plan is reachable. Use Retry to continue.')).toBeInTheDocument();
  });

  it('hides the check when the plan no longer exists', async () => {
    checkPlanConnectivity.mockRejectedValue(new NotFoundError('gone'));
    renderConnectivityBanner();
    await advance(5_000);
    expect(screen.queryByRole('button', { name: 'Check connection & retry' })).not.toBeInTheDocument();
    await advance(60_000);
    expect(checkPlanConnectivity).toHaveBeenCalledOnce();
  });

  it('reports a check request that failed', async () => {
    checkPlanConnectivity.mockRejectedValue(new Error('offline'));
    renderConnectivityBanner();
    await advance(5_000);
    expect(screen.getByText(/Check failed · checked \d\d:\d\d:\d\d/)).toBeInTheDocument();
  });

  it('bounds background checking by time even when checks are slow', async () => {
    checkPlanConnectivity.mockImplementation(
      () => new Promise((resolve) => setTimeout(() => resolve({ status: 'unreachable', message: 'VPN down' }), 10_000)),
    );
    renderConnectivityBanner();
    await advance(10 * 60_000 + 10_000);
    const calls = checkPlanConnectivity.mock.calls.length;
    expect(calls).toBeLessThanOrEqual(41);
    expect(screen.getByText('Stopped checking automatically')).toBeInTheDocument();
    await advance(60_000);
    expect(checkPlanConnectivity.mock.calls.length).toBe(calls);
  });

  it('does not resume from a check whose timer fired after the window', async () => {
    checkPlanConnectivity.mockResolvedValue({ status: 'reachable' });
    const { onRetry } = renderConnectivityBanner();
    // The machine sleeps through the whole window before the first tick runs.
    vi.setSystemTime(Date.now() + 11 * 60_000);
    await advance(5_000);
    expect(checkPlanConnectivity).not.toHaveBeenCalled();
    expect(onRetry).not.toHaveBeenCalled();
    expect(screen.getByText('Stopped checking automatically')).toBeInTheDocument();
  });

  it('keeps checking after a failed request', async () => {
    checkPlanConnectivity.mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce({ status: 'reachable' });
    const { onRetry } = renderConnectivityBanner();
    await advance(10_000);
    expect(onRetry).toHaveBeenCalledOnce();
  });
});
