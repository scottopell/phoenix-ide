import { act, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { CredentialHelperPanel } from './CredentialHelperPanel';

afterEach(() => vi.unstubAllGlobals());

it('clears sign-in output and closes the old stream when the helper plan changes', () => {
  const streams: FakeEventSource[] = [];
  class FakeEventSource extends EventTarget {
    close = vi.fn();

    constructor(readonly url: string) {
      super();
      streams.push(this);
    }
  }
  vi.stubGlobal('EventSource', FakeEventSource);

  const dismiss = vi.fn();
  const { rerender } = render(<CredentialHelperPanel active onDismiss={dismiss} plan="work" />);
  const work = streams[0]!;
  act(() => {
    work.dispatchEvent(new MessageEvent('message', {
      data: JSON.stringify({ type: 'line', text: 'Work account sign-in code' }),
    }));
  });
  expect(screen.getByText('Work account sign-in code')).toBeVisible();

  rerender(<CredentialHelperPanel active onDismiss={dismiss} plan="personal" />);
  expect(work.close).toHaveBeenCalledOnce();
  expect(streams[1]?.url).toContain('plan=personal');
  expect(screen.queryByText('Work account sign-in code')).not.toBeInTheDocument();
});

function stubEventSource() {
  const streams: FakeStream[] = [];
  class FakeStream extends EventTarget {
    close = vi.fn();
    onerror: (() => void) | null = null;

    constructor(readonly url: string) {
      super();
      streams.push(this);
    }

    emit(data: object) {
      act(() => {
        this.dispatchEvent(new MessageEvent('message', { data: JSON.stringify(data) }));
      });
    }
  }
  vi.stubGlobal('EventSource', FakeStream);
  return streams;
}

it('calls onComplete once when the helper completes', () => {
  const streams = stubEventSource();
  const onComplete = vi.fn();
  render(<CredentialHelperPanel active onDismiss={vi.fn()} plan="work" onComplete={onComplete} />);
  streams[0]!.emit({ type: 'complete' });
  streams[0]!.emit({ type: 'complete' });
  expect(onComplete).toHaveBeenCalledOnce();
  expect(screen.getByText(/Authenticated/)).toBeInTheDocument();
});

it('shows the connectivity message and does not rerun the helper automatically', () => {
  vi.useFakeTimers();
  try {
    const streams = stubEventSource();
    const onComplete = vi.fn();
    render(<CredentialHelperPanel active onDismiss={vi.fn()} plan="work" onComplete={onComplete} />);
    streams[0]!.emit({
      type: 'error',
      exit_code: 1,
      stderr: 'token fetch failed',
      connectivity_message: 'Connect the VPN to reach gateway.',
    });
    expect(screen.getByRole('alert')).toHaveTextContent('Connect the VPN to reach gateway.');
    expect(screen.getByText(/Auth failed/)).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    expect(streams).toHaveLength(1);
    expect(onComplete).not.toHaveBeenCalled();
  } finally {
    vi.useRealTimers();
  }
});

it('still reruns the helper automatically for an ordinary failure', () => {
  vi.useFakeTimers();
  try {
    const streams = stubEventSource();
    render(<CredentialHelperPanel active onDismiss={vi.fn()} plan="work" />);
    streams[0]!.emit({ type: 'error', exit_code: 1, stderr: 'boom' });
    act(() => {
      vi.advanceTimersByTime(2_000);
    });
    expect(streams).toHaveLength(2);
  } finally {
    vi.useRealTimers();
  }
});
