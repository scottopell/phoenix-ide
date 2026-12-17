import { cleanup, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { api } from '../api';
import { DirectTurnCancellationStatus } from './DirectTurnCancellationStatus';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it('reads the settled occurrence after terminal SSE progress and keeps it labelled as history', async () => {
  const getReceipt = vi.spyOn(api, 'getLastDirectTurnCancellation')
    .mockResolvedValueOnce(null)
    .mockResolvedValueOnce({
      transcript_id: 'predecessor', turn_id: '41', settled_generation: '2', kind: 'explicit_stop',
    })
    .mockResolvedValueOnce({
      transcript_id: 'current', turn_id: '42', settled_generation: '2', kind: 'runtime_interruption',
    })
    .mockResolvedValueOnce({
      transcript_id: 'current', turn_id: '43', settled_generation: '2', kind: 'unknown',
    });
  const view = render(<DirectTurnCancellationStatus conversationId="current" phaseSequence={1} stopHistoryRefresh={0} connected />);
  await waitFor(() => expect(getReceipt).toHaveBeenCalledTimes(1));
  expect(screen.queryByRole('status')).toBeNull();

  view.rerender(<DirectTurnCancellationStatus conversationId="current" phaseSequence={2} stopHistoryRefresh={0} connected />);
  await screen.findByText('Cancellation history · turn 41: Stopped by an explicit Stop');
  view.rerender(<DirectTurnCancellationStatus conversationId="current" phaseSequence={3} stopHistoryRefresh={0} connected />);
  await screen.findByText('Cancellation history · turn 42: Interrupted by the runtime');
  view.rerender(<DirectTurnCancellationStatus conversationId="current" phaseSequence={4} stopHistoryRefresh={0} connected />);
  await screen.findByText('Cancellation history · turn 43: Cancelled · cause unknown');
});
