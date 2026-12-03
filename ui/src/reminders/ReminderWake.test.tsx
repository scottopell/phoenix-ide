import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { startTransition, useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api, ApiResponseError } from '../api';
import type { Reminder } from '../generated/Reminder';
import type { ReminderOverview } from '../generated/ReminderOverview';
import { ReminderAnnouncement, ReminderWakeStatus } from './ReminderWake';
import { useConversationReminders } from './useConversationReminders';
import { formatReminderTime, formatReminderWakeTime, normalizeReminderLocalInput, reminderLocalInput } from './reminderTime';

function ReminderStatusHarness({ conversationId, readOnly = false }: { conversationId: string | null; readOnly?: boolean }) {
  const handle = useConversationReminders(conversationId);
  return <><ReminderAnnouncement handle={handle} /><ReminderWakeStatus key={conversationId} handle={handle} readOnly={readOnly} /></>;
}

const WAKE = /wake|due/;

function reminder(overrides: Partial<Reminder> = {}): Reminder {
  return { id: 'rem-1', product_conversation_id: 'product-1', text: 'Inspect Safari',
    due_at_us: Date.parse('2030-01-01T19:30:00Z') * 1000, timezone: 'America/New_York',
    revision: 1, created_at_us: 1, state: { kind: 'scheduled' }, ...overrides };
}

function overview(reminders: Reminder[], awaiting_admission = 0): ReminderOverview {
  return { reminders, awaiting_admission };
}

beforeEach(() => {
  vi.spyOn(api, 'listReminders').mockResolvedValue(overview([]));
  vi.spyOn(api, 'manageReminder').mockResolvedValue();
});
afterEach(() => { vi.restoreAllMocks(); });

async function expandReminders() {
  const toggle = await screen.findByRole('button', { name: WAKE });
  if (toggle.getAttribute('aria-expanded') === 'false') fireEvent.click(toggle);
}

describe('reminder visibility and management', () => {
  it('uses a compact, accessible status for an unloaded list, not an empty claim', async () => {
    vi.mocked(api.listReminders).mockRejectedValueOnce(new Error('Load failed')).mockResolvedValue(overview([]));
    render(<ReminderStatusHarness conversationId="owner" />);
    const item = await screen.findByRole('button', { name: 'wake unknown' });
    const status = document.querySelector('.reminders-announcement');
    expect(status).toHaveTextContent('Reminder list: Reminders not loaded');
    expect(status).toHaveAttribute('aria-live', 'polite');
    fireEvent.click(item);
    expect(screen.getByText('Reminders not loaded')).toBeInTheDocument();
    const details = screen.getByText('Details').closest('details');
    expect(details).not.toHaveAttribute('open');
    fireEvent.click(screen.getByText('Details'));
    expect(details).toHaveAttribute('open');
    expect(details).toHaveTextContent('Load failed');
    fireEvent.click(screen.getByRole('button', { name: 'Retry reminders' }));
    await waitFor(() => expect(screen.queryByText('Reminders not loaded')).not.toBeInTheDocument());
    expect(screen.getByText('No upcoming reminders.')).toBeInTheDocument();
    expect(api.listReminders).toHaveBeenCalledTimes(2);
  });

  it('starts closed with one compact due + next-wake item and no reminder details or actions', async () => {
    vi.mocked(api.listReminders).mockResolvedValue(overview([
      reminder({ text: 'Private due detail', state: { kind: 'due', occurred_at_us: 2 } }),
      reminder({ id: 'scheduled', text: 'Private scheduled detail' }),
      reminder({ id: 'cancelled', text: 'Private cancelled detail', state: { kind: 'cancelled', cancelled_at_us: 3 } }),
    ], 1));
    render(<ReminderStatusHarness conversationId="owner" />);
    const toggle = await screen.findByRole('button', { name: WAKE });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(toggle).toHaveTextContent(`1 due · next wake ${formatReminderWakeTime(reminder())}`);
    expect(toggle).toHaveClass('statebar-reminder--due');
    expect(screen.queryByText('Private due detail')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Cancel reminder' })).not.toBeInTheDocument();
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByText('Private due detail')).toBeInTheDocument();
    expect(screen.getByText('Private scheduled detail')).toBeInTheDocument();
    expect(screen.queryByText('Private cancelled detail')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cancel reminder' })).toBeInTheDocument();
  });

  it.each([
    { label: 'due', awaiting: 1, rows: [reminder({ state: { kind: 'due', occurred_at_us: 2 } })], summary: '1 due' },
    { label: 'scheduled', awaiting: 0, rows: [reminder()], summary: `next wake ${formatReminderWakeTime(reminder())}` },
  ])('summarizes the server state for $label reminders', async ({ rows, summary, awaiting }) => {
    vi.mocked(api.listReminders).mockResolvedValue(overview(rows, awaiting));
    render(<ReminderStatusHarness conversationId="owner" />);
    expect(await screen.findByRole('button', { name: WAKE })).toHaveTextContent(summary);
  });

  it('clears the due badge when the same occurrence is accepted', async () => {
    const rows = [reminder({ state: { kind: 'due', occurred_at_us: 2 } })];
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview(rows, 1)).mockResolvedValue(overview(rows));
    render(<ReminderStatusHarness conversationId="owner" />);
    expect(await screen.findByRole('button', { name: '1 due' })).toBeInTheDocument();
    fireEvent.focus(window);
    const history = await screen.findByRole('button', { name: 'Reminder history' });
    expect(history).not.toHaveClass('statebar-reminder--due');
    fireEvent.click(history);
    expect(screen.getByText('Deadline reached')).toBeInTheDocument();
  });

  it.each([
    { label: 'empty', rows: [] as Reminder[] },
    { label: 'cancelled-only', rows: [reminder({ state: { kind: 'cancelled', cancelled_at_us: 3 } })] },
  ])('renders no item for a loaded $label list', async ({ rows }) => {
    vi.mocked(api.listReminders).mockResolvedValue(overview(rows));
    render(<ReminderStatusHarness conversationId="owner" />);
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(1));
    await act(async () => {});
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
    expect(screen.queryByText('Deadline reached')).not.toBeInTheDocument();
  });

  it('keeps error and unconfirmed outcomes reachable after closing the popover', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder(), reminder({ id: 'rem-2', text: 'Second reminder' })]))
      .mockRejectedValue(new Error('Load failed'));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new ApiResponseError('Already due', 409))
      .mockRejectedValueOnce(new Error('Network response lost'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click((await screen.findAllByRole('button', { name: 'Cancel reminder' }))[0]!);
    await screen.findByText('Could not cancel reminder: Already due');
    fireEvent.click(screen.getAllByRole('button', { name: 'Cancel reminder' })[1]!);
    await screen.findByText('Could not confirm cancel reminder: Network response lost');
    const item = screen.getByRole('button', { name: WAKE });
    fireEvent.click(item);
    expect(item).toHaveAttribute('aria-expanded', 'false');
    expect(item).toHaveTextContent('next wake');
    fireEvent.click(item);
    expect(screen.getAllByRole('alert')).toHaveLength(2);
  });

  it('stays closed after refresh and resets when conversation ownership changes', async () => {
    vi.mocked(api.listReminders).mockResolvedValue(overview([reminder()]));
    const { rerender } = render(<ReminderStatusHarness conversationId="owner" />);
    const toggle = await screen.findByRole('button', { name: WAKE });
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    fireEvent.click(toggle);
    window.dispatchEvent(new Event('online'));
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
    expect(screen.getByRole('button', { name: WAKE })).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('Inspect Safari')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: WAKE }));
    expect(screen.getByText('Inspect Safari')).toBeInTheDocument();
    rerender(<ReminderStatusHarness conversationId="other" />);
    const otherToggle = await screen.findByRole('button', { name: WAKE });
    expect(otherToggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('Inspect Safari')).not.toBeInTheDocument();
  });

  it('lists read-only reminders with management actions disabled', async () => {
    vi.mocked(api.listReminders).mockResolvedValue(overview([reminder()]));
    render(<ReminderStatusHarness conversationId="owner" readOnly />);
    const toggle = await screen.findByRole('button', { name: WAKE });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(toggle);
    expect(screen.getByText('Inspect Safari')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Reschedule' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Cancel reminder' })).toBeDisabled();
  });

  it('clamps long reminder text with an in-row toggle that reveals the full text', async () => {
    const long = Array.from({ length: 6 }, (_, index) => `Line ${index + 1}: long reminder body`).join('\n');
    vi.mocked(api.listReminders).mockResolvedValue(overview([reminder({ text: long }), reminder({ id: 'short', text: 'Short one' })]));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    const text = (await screen.findByText(/Line 1: long reminder body/)).closest('p')!;
    expect(text).toHaveClass('reminder-card__text--clamped');
    expect(text).toHaveTextContent('Line 6: long reminder body');
    const toggles = screen.getAllByRole('button', { name: 'Show full text' });
    expect(toggles).toHaveLength(1);
    expect(screen.getAllByRole('button', { name: 'Cancel reminder' })).toHaveLength(2);
    fireEvent.click(toggles[0]!);
    expect(text).not.toHaveClass('reminder-card__text--clamped');
    expect(screen.getByRole('button', { name: 'Show less' })).toHaveAttribute('aria-expanded', 'true');
  });

  it('loads the new owner after a transition switch that an urgent update interrupts', async () => {
    vi.mocked(api.listReminders).mockImplementation(async (id) => overview([reminder({ id: `r-${id}`, text: `${id} reminder` })]));
    function Host() {
      const [owner, setOwner] = useState('a');
      const [, setTick] = useState(0);
      return <>
        <button type="button" onClick={() => {
          startTransition(() => setOwner('b'));
          setTick((tick) => tick + 1);
        }}>switch</button>
        <ReminderStatusHarness conversationId={owner} />
      </>;
    }
    render(<Host />);
    await expandReminders();
    expect(await screen.findByText('a reminder')).toBeInTheDocument();
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'switch' })); });
    await expandReminders();
    expect(await screen.findByText('b reminder')).toBeInTheDocument();
    expect(screen.queryByText('a reminder')).not.toBeInTheDocument();
  });

  it('scopes the in-flight save to its owner across a conversation switch', async () => {
    vi.mocked(api.listReminders).mockImplementation(async (id) => overview([reminder({ id: `r-${id}`, text: `${id} reminder` })]));
    let settleA!: () => void;
    vi.mocked(api.manageReminder)
      .mockImplementationOnce(() => new Promise<void>((resolve) => { settleA = resolve; }))
      .mockImplementationOnce(() => new Promise<void>(() => {}));
    const { rerender } = render(<ReminderStatusHarness conversationId="a" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel reminder' }));
    expect(screen.getByRole('button', { name: 'Cancel reminder' })).toBeDisabled();
    rerender(<ReminderStatusHarness conversationId="b" />);
    await expandReminders();
    expect(await screen.findByText('b reminder')).toBeInTheDocument();
    const bCancel = screen.getByRole('button', { name: 'Cancel reminder' });
    expect(bCancel).toBeEnabled();
    fireEvent.click(bCancel);
    expect(bCancel).toBeDisabled();
    await act(async () => { settleA(); });
    expect(screen.getByRole('button', { name: 'Cancel reminder' })).toBeDisabled();
    expect(screen.queryByText(/saved — list not refreshed/)).not.toBeInTheDocument();
  });

  it('ignores a list failure that belongs to the previous owner', async () => {
    let rejectA!: (error: Error) => void;
    vi.mocked(api.listReminders).mockImplementation((id) => (id === 'a'
      ? new Promise<ReminderOverview>((_resolve, fail) => { rejectA = fail; })
      : Promise.resolve(overview([reminder({ id: 'r-b', text: 'b reminder' })]))));
    const { rerender } = render(<ReminderStatusHarness conversationId="a" />);
    rerender(<ReminderStatusHarness conversationId="b" />);
    await expandReminders();
    expect(await screen.findByText('b reminder')).toBeInTheDocument();
    await act(async () => { rejectA(new Error('Load failed')); });
    expect(document.querySelector('.reminders-announcement')).toBeEmptyDOMElement();
    expect(screen.queryByText('Reminders may be out of date')).not.toBeInTheDocument();
  });

  it('makes no request without a reminder owner', async () => {
    render(<ReminderStatusHarness conversationId={null} />);
    await act(async () => {});
    expect(api.listReminders).not.toHaveBeenCalled();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('keeps the live region mounted while the first request is pending and announces its failure', async () => {
    let reject!: (error: Error) => void;
    vi.mocked(api.listReminders).mockImplementationOnce(() => new Promise<ReminderOverview>((_resolve, fail) => { reject = fail; }));
    render(<ReminderStatusHarness conversationId="owner" />);
    const status = document.querySelector('.reminders-announcement');
    expect(status).toBeEmptyDOMElement();
    await act(async () => { reject(new Error('Load failed')); });
    expect(status).toHaveTextContent('Reminder list: Reminders not loaded');
  });

  it('retains due cards as explicitly stale through repeated failures, then clears the status on reconnect', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder({ state: { kind: 'due', occurred_at_us: 2 } })], 1))
      .mockRejectedValueOnce(new Error('Load failed')).mockRejectedValueOnce(new Error('Load failed'))
      .mockResolvedValue(overview([reminder({ state: { kind: 'due', occurred_at_us: 2 } })], 1));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    expect(await screen.findByText('Deadline reached')).toBeInTheDocument();
    fireEvent.focus(window);
    await screen.findByText('Reminders may be out of date');
    const status = document.querySelector('.reminders-announcement');
    expect(status).toHaveTextContent('Reminder list: Reminders may be out of date');
    expect(screen.getByText('Inspect Safari')).toBeInTheDocument();
    expect(document.querySelectorAll('.reminders-announcement')).toHaveLength(1);
    fireEvent.focus(window);
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(3));
    expect(document.querySelectorAll('.reminders-announcement')).toHaveLength(1);
    window.dispatchEvent(new Event('online'));
    await waitFor(() => expect(screen.queryByText('Reminders may be out of date')).not.toBeInTheDocument());
    expect(screen.getByText('Deadline reached')).toBeInTheDocument();
    expect(api.listReminders).toHaveBeenCalledTimes(4);
  });

  it('distinguishes a previously loaded empty list from an unknown initial failure', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([])).mockRejectedValueOnce(new Error('Load failed'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(1));
    fireEvent.focus(window);
    const item = await screen.findByRole('button', { name: 'wake unknown' });
    expect(document.querySelector('.reminders-announcement')).toHaveTextContent('Reminders may be out of date');
    fireEvent.click(item);
    expect(screen.getByText('Reminders may be out of date')).toBeInTheDocument();
    expect(screen.getByText('No upcoming reminders.')).toBeInTheDocument();
    expect(screen.queryByText('Deadline reached')).not.toBeInTheDocument();
  });

  it('keeps an uncertain cancellation actionable without silently replaying the mutation', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()])).mockRejectedValueOnce(new Error('Load failed'));
    vi.mocked(api.manageReminder).mockRejectedValue(new Error('Network error'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel reminder' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not confirm cancel reminder: Network error');
    expect(screen.getByText('Upcoming')).toBeInTheDocument();
    await screen.findByText('Reminders may be out of date');
    expect(document.querySelector('.reminders-announcement')).toHaveTextContent('Reminders may be out of date');
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it.each(['cancel', 'reschedule'] as const)('shows saved truth after an unconfirmed %s response and a fresh read', async (operation) => {
    const saved = operation === 'cancel'
      ? reminder({ state: { kind: 'cancelled', cancelled_at_us: 2 } })
      : reminder({ revision: 2, due_at_us: Date.parse('2030-02-01T15:30:00Z') * 1000 });
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()]))
      .mockResolvedValueOnce(overview([reminder()])).mockResolvedValue(overview([saved]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new Error('Network response lost'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    if (operation === 'reschedule') {
      fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
      fireEvent.change(screen.getByLabelText('Local date and time'), { target: { value: '2030-02-01T10:30' } });
      fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));
    } else {
      fireEvent.click(await screen.findByRole('button', { name: 'Cancel reminder' }));
    }
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
    expect(screen.getByRole('alert')).toHaveTextContent(`Could not confirm ${operation} reminder`);
    fireEvent.focus(window);
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(3));
    await waitFor(() => expect(screen.queryByRole('alert')).not.toBeInTheDocument());
    if (operation === 'cancel') expect(screen.getByText('No upcoming reminders.')).toBeInTheDocument();
    else expect(screen.getByText('Upcoming')).toBeInTheDocument();
    if (operation === 'reschedule') expect(screen.getByText(/Feb 1, 2030/)).toBeInTheDocument();
    expect(screen.queryByText(/Could not (confirm )?(cancel|reschedule) reminder/)).not.toBeInTheDocument();
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('retains uncertainty when a bounded successful read omits the affected reminder', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()])).mockResolvedValue(overview([]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new Error('Network response lost'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel reminder' }));
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
    expect(screen.getByRole('alert')).toHaveTextContent('Could not confirm cancel reminder');
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('preserves one reminder’s unconfirmed outcome when managing another', async () => {
    const other = reminder({ id: 'rem-2', text: 'Other reminder' });
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder(), other])).mockRejectedValueOnce(new Error('Load failed'));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new Error('Network response lost'))
      .mockRejectedValueOnce(new ApiResponseError('Already due', 409));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click((await screen.findAllByRole('button', { name: 'Cancel reminder' }))[0]!);
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
    fireEvent.click(screen.getAllByRole('button', { name: 'Reschedule' })[1]!);
    expect(screen.getByRole('alert')).toHaveTextContent('Could not confirm cancel reminder');
    fireEvent.click(screen.getAllByRole('button', { name: 'Cancel reminder' })[1]!);
    await waitFor(() => expect(screen.getAllByRole('alert')).toHaveLength(2));
    expect(screen.getByText('Could not confirm cancel reminder: Network response lost')).toBeInTheDocument();
    expect(screen.getByText('Could not cancel reminder: Already due')).toBeInTheDocument();
    expect(api.manageReminder).toHaveBeenCalledTimes(2);
  });

  it('keeps a definite rejection for one reminder while editing another', async () => {
    const other = reminder({ id: 'rem-2', text: 'Other reminder' });
    vi.mocked(api.listReminders).mockResolvedValue(overview([reminder(), other]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new ApiResponseError('Already due', 409));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click((await screen.findAllByRole('button', { name: 'Cancel reminder' }))[0]!);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not cancel reminder: Already due');
    fireEvent.click(screen.getAllByRole('button', { name: 'Reschedule' })[1]!);
    expect(screen.getByRole('alert')).toHaveTextContent('Could not cancel reminder: Already due');
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('treats a server error after a possible commit as unconfirmed', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()]))
      .mockResolvedValue(overview([reminder({ state: { kind: 'cancelled', cancelled_at_us: 2 } })]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new ApiResponseError('Internal error', 500));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel reminder' }));
    await waitFor(() => expect(screen.getByText('No upcoming reminders.')).toBeInTheDocument());
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('resolves an unconfirmed reschedule when the saved deadline has already become due', async () => {
    const dueAt = Date.parse('2030-02-01T15:30:00Z') * 1000;
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()]))
      .mockResolvedValue(overview([reminder({ revision: 2, due_at_us: dueAt,
        state: { kind: 'due', occurred_at_us: dueAt } })]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new Error('Network response lost'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
    fireEvent.change(screen.getByLabelText('Local date and time'), { target: { value: '2030-02-01T10:30' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));
    await waitFor(() => expect(screen.getByText('Deadline reached')).toBeInTheDocument());
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('keeps a lost offset-less fold rejection unconfirmed after another writer saves the same wall time', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()]))
      .mockResolvedValue(overview([reminder({ revision: 2, due_at_us: Date.parse('2030-11-03T06:30:00Z') * 1000 })]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new Error('Network response lost'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
    fireEvent.change(screen.getByLabelText('Local date and time'), { target: { value: '2030-11-03T01:30' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));
    await screen.findByText(/Nov 3, 2030/);
    expect(screen.getByRole('alert')).toHaveTextContent('Could not confirm reschedule reminder');
    expect(api.manageReminder).toHaveBeenCalledWith('owner', 'rem-1', 'reschedule', 1,
      { kind: 'at', local_datetime: '2030-11-03T01:30:00', timezone: 'America/New_York', utc_offset: null });
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('does not confirm an offset-less request from a same-second but different saved instant', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()]))
      .mockResolvedValue(overview([reminder({ revision: 2, due_at_us: Date.parse('2030-02-01T15:30:00Z') * 1000 + 123456 })]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new Error('Network response lost'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
    fireEvent.change(screen.getByLabelText('Local date and time'), { target: { value: '2030-02-01T10:30' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));
    await screen.findByText(/Feb 1, 2030/);
    expect(screen.getByRole('alert')).toHaveTextContent('Could not confirm reschedule reminder');
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('matches a saved reschedule against the normalized offset sent to the server', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()]))
      .mockResolvedValue(overview([reminder({ revision: 2, due_at_us: Date.parse('2030-02-01T15:30:00Z') * 1000 })]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new Error('Network response lost'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
    fireEvent.change(screen.getByLabelText('Local date and time'), { target: { value: '2030-02-01T10:30' } });
    fireEvent.change(screen.getByLabelText('UTC offset (optional)'), { target: { value: ' -05:00 ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.getByText(/Feb 1, 2030/)).toBeInTheDocument());
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(api.manageReminder).toHaveBeenCalledWith('owner', 'rem-1', 'reschedule', 1,
      { kind: 'at', local_datetime: '2030-02-01T10:30:00', timezone: 'America/New_York', utc_offset: '-05:00' });
  });

  it('retains a definite HTTP rejection after a successful follow-up read', async () => {
    vi.mocked(api.listReminders).mockResolvedValue(overview([reminder()]));
    vi.mocked(api.manageReminder).mockRejectedValueOnce(new ApiResponseError('Invalid local date', 400));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not reschedule reminder: Invalid local date');
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
    expect(screen.getByRole('alert')).toHaveTextContent('Could not reschedule reminder: Invalid local date');
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('retains a failed reschedule form and marks the list stale if its follow-up refresh fails', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()])).mockRejectedValueOnce(new Error('Load failed'));
    vi.mocked(api.manageReminder).mockRejectedValue(new ApiResponseError('Invalid local date', 400));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not reschedule reminder: Invalid local date');
    expect(screen.getByRole('button', { name: 'Save reminder time' })).toBeInTheDocument();
    await screen.findByText('Reminders may be out of date');
    expect(document.querySelector('.reminders-announcement')).toHaveTextContent('Reminders may be out of date');
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('does not present a confirmed cancellation as a refreshed list when the GET fails', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()])).mockRejectedValueOnce(new Error('Load failed'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel reminder' }));
    await screen.findByText('Reminders may be out of date');
    expect(document.querySelector('.reminders-announcement')).toHaveTextContent('Reminders may be out of date');
    expect(screen.getByText('Cancellation saved — list not refreshed')).toBeInTheDocument();
    const summary = screen.getByRole('button', { name: WAKE });
    expect(summary).toHaveTextContent('wake unknown');
    expect(summary).not.toHaveTextContent('next wake');
    expect(screen.queryByText('Upcoming')).not.toBeInTheDocument();
    expect(screen.queryByText('Cancelled')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Cancel reminder' })).not.toBeInTheDocument();
    expect(api.manageReminder).toHaveBeenCalledTimes(1);
  });

  it('keeps unrelated reminders manageable and both confirmed changes honest during failed refreshes', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder(), reminder({ id: 'rem-2', text: 'Second task' })]))
      .mockRejectedValue(new Error('Load failed'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    expect(await screen.findByText('Second task')).toBeInTheDocument();
    fireEvent.click(screen.getAllByRole('button', { name: 'Cancel reminder' })[0]!);
    await screen.findByText('Cancellation saved — list not refreshed');
    expect(screen.getByRole('button', { name: 'Cancel reminder' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel reminder' }));
    await waitFor(() => expect(screen.getAllByText('Cancellation saved — list not refreshed')).toHaveLength(2));
    expect(screen.queryByRole('button', { name: 'Cancel reminder' })).not.toBeInTheDocument();
    expect(api.manageReminder).toHaveBeenCalledTimes(2);
    expect(vi.mocked(api.manageReminder).mock.calls.map((call) => call[1])).toEqual(['rem-1', 'rem-2']);
  });

  it('aborts a stalled pre-mutation GET and starts a new one after a confirmed cancellation', async () => {
    let oldSignal: AbortSignal | undefined;
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()]))
      .mockImplementationOnce((_id, signal) => {
        oldSignal = signal;
        return new Promise<ReminderOverview>(() => {});
      })
      .mockRejectedValueOnce(new Error('Load failed'));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    await screen.findByRole('button', { name: 'Cancel reminder' });
    fireEvent.focus(window);
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
    fireEvent.click(screen.getByRole('button', { name: 'Cancel reminder' }));
    await screen.findByText('Cancellation saved — list not refreshed');
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(3));
    expect(oldSignal?.aborted).toBe(true);
    await screen.findByText('Reminders may be out of date');
    expect(screen.queryByText('Upcoming')).not.toBeInTheDocument();
  });

  it('shows upcoming and durable due cards independently of a model response', async () => {
    vi.mocked(api.listReminders).mockResolvedValue(overview([reminder(), reminder({ id: 'due', text: 'Capture storage', state: { kind: 'due', occurred_at_us: 2 } })]));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    expect(await screen.findByText('Deadline reached')).toBeInTheDocument();
    expect(screen.getByText('Upcoming')).toBeInTheDocument();
    expect(screen.getByText('Capture storage')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Cancel reminder' })).toHaveLength(1);
    expect(screen.getAllByText(/America\/New_York/)).toHaveLength(2);
  });

  it('formats the saved IANA zone and sends datetime-local minutes with seconds', () => {
    expect(reminderLocalInput(reminder())).toBe('2030-01-01T14:30:00');
    expect(formatReminderTime(reminder())).toContain('GMT-5');
    expect(normalizeReminderLocalInput('2030-01-01T14:30')).toBe('2030-01-01T14:30:00');
  });

  it('cancels the observed revision then refreshes the durable record', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()])).mockResolvedValue(overview([reminder({ state: { kind: 'cancelled', cancelled_at_us: 2 } })]));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel reminder' }));
    await waitFor(() => expect(api.manageReminder).toHaveBeenCalledWith('owner', 'rem-1', 'cancel', 1, undefined));
    expect(await screen.findByText('No upcoming reminders.')).toBeInTheDocument();
    expect(screen.queryByText('Inspect Safari')).not.toBeInTheDocument();
  });

  it('keeps the edit revision when a background refresh changes the saved reminder', async () => {
    vi.mocked(api.listReminders).mockResolvedValueOnce(overview([reminder()])).mockResolvedValue(overview([reminder({ revision: 2 })]));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
    fireEvent.focus(window);
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
    fireEvent.change(screen.getByLabelText('Local date and time'), { target: { value: '2030-02-01T10:30' } });
    fireEvent.change(screen.getByLabelText('UTC offset (optional)'), { target: { value: '-05:00' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));
    await waitFor(() => expect(api.manageReminder).toHaveBeenCalledWith('owner', 'rem-1', 'reschedule', 1, {
      kind: 'at', local_datetime: '2030-02-01T10:30:00', timezone: 'America/New_York', utc_offset: '-05:00',
    }));
  });

  it('reloads on revision conflict and requires a fresh edit', async () => {
    vi.mocked(api.listReminders).mockResolvedValue(overview([reminder()]));
    vi.mocked(api.manageReminder).mockRejectedValue(new ApiResponseError('This reminder changed.', 409));
    render(<ReminderStatusHarness conversationId="owner" />);
    await expandReminders();
    fireEvent.click(await screen.findByRole('button', { name: 'Reschedule' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save reminder time' }));

    expect(await screen.findByRole('alert')).toHaveTextContent('This reminder changed.');
    expect(screen.queryByRole('button', { name: 'Save reminder time' })).not.toBeInTheDocument();
    await waitFor(() => expect(api.listReminders).toHaveBeenCalledTimes(2));
  });

  it('ignores a previous route response and aborts its request', async () => {
    let resolveOld!: (result: ReminderOverview) => void;
    vi.mocked(api.listReminders).mockImplementation((id) => id === 'old' ? new Promise((resolve) => { resolveOld = resolve; }) : Promise.resolve(overview([reminder({ text: 'New owner reminder' })])));
    const { rerender } = render(<ReminderStatusHarness conversationId="old" />);
    const oldSignal = vi.mocked(api.listReminders).mock.calls[0]?.[1];
    rerender(<ReminderStatusHarness conversationId="new" />);
    await expandReminders();
    expect(await screen.findByText('New owner reminder')).toBeInTheDocument();
    await act(async () => { resolveOld(overview([reminder({ text: 'Stale owner reminder' })])); });
    expect(oldSignal?.aborted).toBe(true);
    expect(screen.queryByText('Stale owner reminder')).not.toBeInTheDocument();
  });

  it('coalesces refresh requests while a fetch is outstanding', async () => {
    let resolve!: (result: ReminderOverview) => void;
    vi.mocked(api.listReminders).mockImplementationOnce(() => new Promise((done) => { resolve = done; })).mockResolvedValue(overview([]));
    render(<ReminderStatusHarness conversationId="owner" />);
    fireEvent.focus(window);
    fireEvent.focus(window);
    expect(api.listReminders).toHaveBeenCalledTimes(1);
    await act(async () => { resolve(overview([])); });
    expect(api.listReminders).toHaveBeenCalledTimes(2);
  });
});
