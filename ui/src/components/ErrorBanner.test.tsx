import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { ErrorBanner } from './ErrorBanner';
import { getErrorPresentation } from '../errorPresentation';

vi.mock('../codexQuota', () => ({
  useCodexQuota: () => null,
}));

vi.mock('../api', () => ({
  api: { codexResetCredits: async () => ({ type: 'signed_out' }) },
}));

vi.mock('../modelsPoller', () => ({
  refreshModels: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('./CodexLoginPanel', () => ({
  CodexLoginPanel: ({ onDismiss }: { onDismiss: () => void }) => (
    <button onClick={onDismiss}>Close test sign-in</button>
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
