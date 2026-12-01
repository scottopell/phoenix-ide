import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { AutomaticContinuationControl } from './AutomaticContinuationControl';
import type { AutomaticContinuationView } from '../api';

const { apiMock } = vi.hoisted(() => ({
  apiMock: {
    getProductConversationAutomaticContinuation: vi.fn(),
    updateProductConversationAutomaticContinuation: vi.fn(),
    getCoordinatorAutomaticContinuation: vi.fn(),
    updateCoordinatorAutomaticContinuation: vi.fn(),
    continueConversation: vi.fn(),
  },
}));

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api');
  return { ...actual, api: { ...actual.api, ...apiMock } };
});

function view(overrides: Partial<AutomaticContinuationView> = {}): AutomaticContinuationView {
  return {
    aggregate: { kind: 'ordinary', product_conversation_id: 'pc-1' },
    auto_continue_on_context_exhaustion: false,
    admission: null,
    ...overrides,
  };
}

async function openControl() {
  fireEvent.click(await screen.findByText(/Auto-continue/));
  return screen.findByRole('checkbox', { name: 'Automatically accept future generated handoffs and continue' });
}

describe('AutomaticContinuationControl', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.useRealTimers();
    apiMock.getProductConversationAutomaticContinuation.mockResolvedValue(view());
    apiMock.updateProductConversationAutomaticContinuation.mockResolvedValue(view({
      auto_continue_on_context_exhaustion: true,
    }));
    apiMock.getCoordinatorAutomaticContinuation.mockResolvedValue(view({
      aggregate: { kind: 'coordinator', product_conversation_id: 'coordinator-pc' },
    }));
    apiMock.updateCoordinatorAutomaticContinuation.mockResolvedValue(view({
      aggregate: { kind: 'coordinator', product_conversation_id: 'coordinator-pc' },
      auto_continue_on_context_exhaustion: true,
    }));
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('reports unknown status and attention when the initial load fails', async () => {
    apiMock.getCoordinatorAutomaticContinuation.mockRejectedValueOnce(new Error('offline'));
    const onStatusChange = vi.fn();

    render(<AutomaticContinuationControl scope={{ kind: 'coordinator' }} onStatusChange={onStatusChange} />);

    expect(await screen.findByText('offline')).toBeInTheDocument();
    await waitFor(() => expect(onStatusChange).toHaveBeenLastCalledWith('…', 'load-failed'));
    expect(screen.getByText('offline')).toBeVisible();
    const summary = screen.getByText(/Auto-continue/).closest('summary');
    expect(summary).toHaveTextContent('Auto-continue …');
    expect(summary).not.toHaveTextContent('Off');
    expect(summary).not.toHaveTextContent('On');
  });

  it('leaves an ordinary conversation collapsed when its initial load fails', async () => {
    vi.useFakeTimers();
    apiMock.getProductConversationAutomaticContinuation.mockReset().mockRejectedValue(new Error('offline'));
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);
    const details = screen.getByTestId('automatic-continuation-control');

    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(screen.getByText('offline')).not.toBeVisible();
    expect(details).not.toHaveAttribute('open');

    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(apiMock.getProductConversationAutomaticContinuation).toHaveBeenCalledTimes(3);
    expect(details).not.toHaveAttribute('open');
  });

  it('leaves an ordinary conversation collapsed for a failed admission with no actionable failure', async () => {
    apiMock.getProductConversationAutomaticContinuation.mockResolvedValue(view({
      admission: { predecessor_transcript_row_id: 'row', phase: 'failed', no_progress_attempts: 5, actionable_failure: null },
    }));
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);
    expect(await screen.findByText('Failed', { selector: 'strong' })).not.toBeVisible();
    await act(async () => { await Promise.resolve(); });
    expect(screen.getByTestId('automatic-continuation-control')).not.toHaveAttribute('open');
  });

  it('opens an ordinary conversation on each poll that returns an actionable failed admission', async () => {
    vi.useFakeTimers();
    apiMock.getProductConversationAutomaticContinuation.mockImplementation(async () => view({
      admission: {
        predecessor_transcript_row_id: 'row', phase: 'failed', no_progress_attempts: 5,
        actionable_failure: {
          message: 'Successor dispatch could not be accepted.', first_message_id: 'm',
          accepted_handoff: 'handoff', opening_authority: 'generated_predecessor_context',
        },
      },
    }));
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);
    const details = screen.getByTestId('automatic-continuation-control');
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(details).toHaveAttribute('open');
    details.removeAttribute('open');
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
    expect(details).toHaveAttribute('open');
  });

  it('leaves the Coordinator collapsed by the user while polls repeat the same failed admission', async () => {
    vi.useFakeTimers();
    const failure = (row: string) => view({
      admission: {
        predecessor_transcript_row_id: row, phase: 'failed', no_progress_attempts: 5,
        actionable_failure: {
          message: 'Successor dispatch could not be accepted.', first_message_id: 'm',
          accepted_handoff: 'handoff', opening_authority: 'generated_predecessor_context',
        },
      },
    });
    apiMock.getCoordinatorAutomaticContinuation.mockImplementation(async () => failure('row-1'));
    render(<AutomaticContinuationControl scope={{ kind: 'coordinator' }} />);
    const details = screen.getByTestId('automatic-continuation-control');
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(details).toHaveAttribute('open');
    details.removeAttribute('open');
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
    expect(details).not.toHaveAttribute('open');
    apiMock.getCoordinatorAutomaticContinuation.mockImplementation(async () => failure('row-2'));
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
    expect(details).toHaveAttribute('open');
  });

  describe('when a mounted control changes scope', () => {
    const ordinary = { kind: 'ordinary', reference: 'pc-1' } as const;
    const coordinator = { kind: 'coordinator' } as const;
    const pending = () => new Promise<AutomaticContinuationView>(() => {});
    const flush = () => act(async () => { await vi.advanceTimersByTimeAsync(0); });
    const control = () => screen.getByTestId('automatic-continuation-control');
    const actionable = (message: string) => view({
      admission: {
        predecessor_transcript_row_id: 'row', phase: 'failed', no_progress_attempts: 5,
        actionable_failure: {
          message, first_message_id: 'm', accepted_handoff: 'handoff', opening_authority: 'generated_predecessor_context',
        },
      },
    });

    beforeEach(() => { vi.useFakeTimers(); });

    it.each([
      ['ordinary load failure', ordinary, coordinator, () => Promise.reject(new Error('offline'))],
      ['Coordinator load failure', coordinator, ordinary, () => Promise.reject(new Error('offline'))],
      ['ordinary non-actionable failed admission', ordinary, coordinator, async () => view({
        admission: { predecessor_transcript_row_id: 'row', phase: 'failed', no_progress_attempts: 5, actionable_failure: null },
      })],
      ['ordinary actionable failed admission', ordinary, coordinator, async () => actionable('Old failure')],
      ['Coordinator actionable failed admission', coordinator, ordinary, async () => actionable('Old failure')],
    ])('does not open the new scope for the old %s', async (_, from, to, answer) => {
      const request = (kind: string) => kind === 'ordinary'
        ? apiMock.getProductConversationAutomaticContinuation
        : apiMock.getCoordinatorAutomaticContinuation;
      request(from.kind).mockReset().mockImplementation(answer);
      request(to.kind).mockReset().mockImplementation(pending);
      const onStatusChange = vi.fn();
      const { rerender } = render(<AutomaticContinuationControl scope={from} onStatusChange={onStatusChange} />);
      await flush();
      control().removeAttribute('open');
      onStatusChange.mockClear();

      rerender(<AutomaticContinuationControl scope={to} onStatusChange={onStatusChange} />);
      await flush();

      expect(control()).not.toHaveAttribute('open');
      expect(onStatusChange.mock.calls).toEqual([['…', null]]);
    });
  });

  it('opens the Coordinator for a failed admission with no actionable failure', async () => {
    apiMock.getCoordinatorAutomaticContinuation.mockResolvedValue(view({
      admission: { predecessor_transcript_row_id: 'row', phase: 'failed', no_progress_attempts: 5, actionable_failure: null },
    }));
    const onStatusChange = vi.fn();
    render(<AutomaticContinuationControl scope={{ kind: 'coordinator' }} onStatusChange={onStatusChange} />);
    const phase = await screen.findByText('Failed', { selector: 'strong' });
    await waitFor(() => expect(phase).toBeVisible());
    expect(screen.getByTestId('automatic-continuation-control')).toHaveAttribute('open');
    expect(onStatusChange).toHaveBeenLastCalledWith('Off · Failed', 'admission-failed:row');
  });

  it('clears a load failure once a later poll succeeds', async () => {
    vi.useFakeTimers();
    apiMock.getCoordinatorAutomaticContinuation.mockRejectedValueOnce(new Error('offline'));
    const onStatusChange = vi.fn();
    render(<AutomaticContinuationControl scope={{ kind: 'coordinator' }} onStatusChange={onStatusChange} />);
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(onStatusChange).toHaveBeenLastCalledWith('…', 'load-failed');
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
    expect(onStatusChange).toHaveBeenLastCalledWith('Off', null);
    expect(screen.queryByText('offline')).toBeNull();
  });

  it('preserves an existing ordinary ProductConversation OFF preference and PUTs the checked value', async () => {
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc/1' }} />);

    const checkbox = await openControl();
    expect(checkbox).not.toBeChecked();
    expect(apiMock.getProductConversationAutomaticContinuation).toHaveBeenCalledWith('pc/1');
    expect(screen.getByText(/Applies only to future entries into context exhaustion/)).toBeInTheDocument();
    expect(screen.getByText(/does not start or resume an already-exhausted conversation/)).toBeInTheDocument();
    expect(screen.getByText(/or cancel continuation work already admitted/)).toBeInTheDocument();

    fireEvent.click(checkbox);
    expect(screen.getByText('Saving…')).toBeInTheDocument();
    await waitFor(() => expect(apiMock.updateProductConversationAutomaticContinuation).toHaveBeenCalledWith('pc/1', true));
    expect(await screen.findByText('Saved')).toBeInTheDocument();
    expect(checkbox).toBeChecked();
  });

  it.each(['ordinary', 'coordinator'] as const)('shows the new %s default ON and allows explicit opt-out', async (kind) => {
    const get = kind === 'ordinary' ? apiMock.getProductConversationAutomaticContinuation : apiMock.getCoordinatorAutomaticContinuation;
    const update = kind === 'ordinary' ? apiMock.updateProductConversationAutomaticContinuation : apiMock.updateCoordinatorAutomaticContinuation;
    const aggregate = kind === 'ordinary'
      ? { kind, product_conversation_id: 'pc-1' }
      : { kind, product_conversation_id: 'coordinator-pc' };
    get.mockResolvedValue(view({ aggregate, auto_continue_on_context_exhaustion: true }));
    update.mockResolvedValue(view({ aggregate, auto_continue_on_context_exhaustion: false }));

    render(<AutomaticContinuationControl scope={kind === 'ordinary' ? { kind, reference: 'pc-1' } : { kind }} />);
    const checkbox = await openControl();
    expect(checkbox).toBeChecked();
    expect(screen.getByText(/New conversations start with this setting on; existing preferences are preserved/)).toBeInTheDocument();
    expect(screen.getByText(/does not authorize unrelated work or unconditional error retries/)).toBeInTheDocument();
    fireEvent.click(checkbox);
    await waitFor(() => expect(update).toHaveBeenCalledWith(...(kind === 'ordinary' ? ['pc-1', false] : [false])));
    expect(await screen.findByText('Saved')).toBeInTheDocument();
    expect(checkbox).not.toBeChecked();
    expect(apiMock.continueConversation).not.toHaveBeenCalled();
  });

  it('uses the Global Coordinator contract and exposes admitted progress', async () => {
    apiMock.getCoordinatorAutomaticContinuation.mockResolvedValueOnce(view({
      aggregate: { kind: 'coordinator', product_conversation_id: 'coordinator-pc' },
      admission: {
        predecessor_transcript_row_id: 'coordinator-row',
        phase: 'ownership_transferred',
        no_progress_attempts: 1,
        actionable_failure: null,
      },
    }));
    render(<AutomaticContinuationControl scope={{ kind: 'coordinator' }} />);

    const checkbox = await openControl();
    expect(checkbox).not.toBeChecked();
    expect(screen.getByText('Ownership transferred', { selector: 'strong' })).toBeInTheDocument();
    expect(screen.getByText(/1 no-progress attempt/)).toBeInTheDocument();

    fireEvent.click(checkbox);
    await waitFor(() => expect(apiMock.updateCoordinatorAutomaticContinuation).toHaveBeenCalledWith(true));
    expect(await screen.findByText('Saved')).toBeInTheDocument();
  });

  it('keeps the server value on save failure and offers an idempotent retry', async () => {
    apiMock.updateProductConversationAutomaticContinuation
      .mockRejectedValueOnce(new Error('Network unavailable'))
      .mockResolvedValueOnce(view({ auto_continue_on_context_exhaustion: true }));
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);

    const checkbox = await openControl();
    fireEvent.click(checkbox);
    expect(await screen.findByRole('alert')).toHaveTextContent('Network unavailable');
    expect(checkbox).not.toBeChecked();

    fireEvent.click(screen.getByRole('button', { name: 'Retry save' }));
    await waitFor(() => expect(apiMock.updateProductConversationAutomaticContinuation).toHaveBeenCalledTimes(2));
    expect(await screen.findByText('Saved')).toBeInTheDocument();
    expect(checkbox).toBeChecked();
  });

  it('does not publish a save response after navigating to another aggregate', async () => {
    let resolveSave: ((next: AutomaticContinuationView) => void) | undefined;
    apiMock.getProductConversationAutomaticContinuation.mockImplementation((reference: string) =>
      Promise.resolve(view({ aggregate: { kind: 'ordinary', product_conversation_id: reference } })),
    );
    apiMock.updateProductConversationAutomaticContinuation.mockImplementationOnce(
      () => new Promise((resolve) => { resolveSave = resolve; }),
    );
    const { rerender } = render(
      <AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-a' }} />,
    );
    const checkbox = await screen.findByRole('checkbox', { name: /automatically accept future generated handoffs/i });
    fireEvent.click(checkbox);
    rerender(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-b' }} />);
    expect(await screen.findByText('Off')).toBeInTheDocument();

    await act(async () => {
      resolveSave?.(view({
        aggregate: { kind: 'ordinary', product_conversation_id: 'pc-a' },
        auto_continue_on_context_exhaustion: true,
      }));
      await Promise.resolve();
    });
    expect(screen.getByText('Off')).toBeInTheDocument();
    expect(screen.queryByText('Saved')).not.toBeInTheDocument();
  });

  it('does not let an older poll overwrite a newer successful save', async () => {
    vi.useFakeTimers();
    let resolvePoll: ((next: AutomaticContinuationView) => void) | undefined;
    apiMock.getProductConversationAutomaticContinuation
      .mockResolvedValueOnce(view({ auto_continue_on_context_exhaustion: false }))
      .mockImplementationOnce(() => new Promise((resolve) => { resolvePoll = resolve; }));
    apiMock.updateProductConversationAutomaticContinuation.mockResolvedValueOnce(
      view({ auto_continue_on_context_exhaustion: true }),
    );
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);

    await act(async () => { await Promise.resolve(); });
    const checkbox = screen.getByRole('checkbox', { name: /automatically accept future generated handoffs/i });
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
    fireEvent.click(checkbox);
    await act(async () => { await Promise.resolve(); });
    expect(checkbox).toBeChecked();

    await act(async () => {
      resolvePoll?.(view({ auto_continue_on_context_exhaustion: false }));
      await Promise.resolve();
    });
    expect(checkbox).toBeChecked();
  });

  it('renders a manual race winner as a terminal superseded admission', async () => {
    apiMock.getProductConversationAutomaticContinuation.mockResolvedValueOnce(view({
      admission: {
        predecessor_transcript_row_id: 'row-exhausted',
        phase: 'superseded',
        no_progress_attempts: 0,
        actionable_failure: null,
      },
    }));
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);

    expect(await screen.findByText('Continued manually', { selector: 'strong' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('refreshes durable progress and exposes a later breaker failure without remounting', async () => {
    vi.useFakeTimers();
    apiMock.getProductConversationAutomaticContinuation
      .mockResolvedValueOnce(view({
        auto_continue_on_context_exhaustion: true,
        admission: {
          predecessor_transcript_row_id: 'row-exhausted',
          phase: 'admitted',
          no_progress_attempts: 0,
          actionable_failure: null,
        },
      }))
      .mockResolvedValueOnce(view({
        auto_continue_on_context_exhaustion: true,
        admission: {
          predecessor_transcript_row_id: 'row-exhausted',
          phase: 'failed',
          no_progress_attempts: 5,
          actionable_failure: {
            message: 'Successor dispatch could not be accepted.',
            first_message_id: 'automatic-first-message',
            accepted_handoff: 'Persisted generated handoff',
          opening_authority: 'generated_predecessor_context',
          },
        },
      }));
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);

    await act(async () => { await Promise.resolve(); });
    expect(screen.getByText('Admitted', { selector: 'strong' })).toBeInTheDocument();
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
    expect(screen.getByRole('alert')).toHaveTextContent('Successor dispatch could not be accepted.');
  });

  it('retries a failed admission through the predecessor operation with the persisted message identity', async () => {
    apiMock.getProductConversationAutomaticContinuation.mockResolvedValueOnce(view({
      admission: {
        predecessor_transcript_row_id: 'row-exhausted',
        phase: 'failed',
        no_progress_attempts: 5,
        actionable_failure: {
          message: 'Dispatch failed.',
          first_message_id: 'automatic-first-message',
          accepted_handoff: 'Persisted generated handoff',
          opening_authority: 'generated_predecessor_context',
        },
      },
    }));
    apiMock.continueConversation.mockResolvedValueOnce({
      conversation_id: 'row-successor',
      status: 'already_exists',
    });
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Retry generated handoff' }));
    await waitFor(() => expect(apiMock.continueConversation).toHaveBeenCalledWith(
      'row-exhausted',
      {
        handoff: 'Persisted generated handoff',
        message_id: 'automatic-first-message',
        retry_failed_automatic: true,
      },
    ));
    expect(await screen.findByText('Generated handoff retry accepted')).toBeInTheDocument();
  });

  it('shows failed admission status with manual generated-handoff recovery guidance', async () => {
    apiMock.getProductConversationAutomaticContinuation.mockResolvedValueOnce(view({
      auto_continue_on_context_exhaustion: true,
      admission: {
        predecessor_transcript_row_id: 'row-exhausted',
        phase: 'failed',
        no_progress_attempts: 5,
        actionable_failure: {
          message: 'Successor dispatch could not be accepted.',
          first_message_id: 'automatic-first-message',
          accepted_handoff: 'Persisted generated handoff',
          opening_authority: 'generated_predecessor_context',
        },
      },
    }));
    render(<AutomaticContinuationControl scope={{ kind: 'ordinary', reference: 'pc-1' }} />);

    const control = await screen.findByTestId('automatic-continuation-control');
    const alert = await screen.findByRole('alert');
    expect(control).toHaveAttribute('open');
    expect(alert).toHaveTextContent('Successor dispatch could not be accepted.');
    expect(alert).toHaveTextContent('Persisted generated handoff');
    expect(alert).toHaveTextContent('same persisted generated handoff and message identity');
    expect(screen.getByRole('button', { name: 'Retry generated handoff' })).toBeEnabled();
    expect(alert).toHaveTextContent('Your automatic continuation setting is unchanged.');
    expect(screen.getByText(/5 no-progress attempts/)).toBeInTheDocument();
  });
});
