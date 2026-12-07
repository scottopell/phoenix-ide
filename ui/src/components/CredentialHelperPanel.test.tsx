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
