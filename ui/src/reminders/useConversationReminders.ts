import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import { api, ApiResponseError } from '../api';
import type { Reminder } from '../generated/Reminder';
import type { ReminderOverview } from '../generated/ReminderOverview';
import { useReminderRefresh } from './useReminderRefresh';
import { normalizeReminderLocalInput, reminderLocalInput, reminderLocalTimeHasUniqueInstant } from './reminderTime';

export type ReminderEdit = { reminder: Reminder; local: string; timezone: string; offset: string };
type UnconfirmedMutation =
  | { kind: 'cancel'; message: string }
  | { kind: 'reschedule'; message: string; revision: number; local: string; timezone: string; offset: string };
export type ConfirmedReminderChange = 'cancel' | 'reschedule';

/** What the status item answers: will this conversation wake itself, and when? */
export type ReminderWake =
  | { kind: 'none' }
  | { kind: 'unknown' }
  | { kind: 'active'; awaitingAdmission: number; next: Reminder | null };

export interface ConversationReminders {
  /** Server rows, `null` until the first successful read. */
  reminders: Reminder[] | null;
  loadError: string | null;
  errors: Record<string, string>;
  unconfirmed: Record<string, UnconfirmedMutation>;
  confirmedChanges: Record<string, ConfirmedReminderChange>;
  edit: ReminderEdit | null;
  setEdit: (edit: ReminderEdit | null) => void;
  saving: boolean;
  manage: (reminder: Reminder, operation: 'cancel' | 'reschedule') => Promise<void>;
  clearError: (id: string) => void;
  refresh: () => void;
  wake: ReminderWake;
  /** Messages or pending outcomes that must stay reachable even when nothing is scheduled. */
  hasPendingOutcome: boolean;
}

const EMPTY = {} as const;

/** A list-read failure tagged with the conversation it was read for. */
class OwnedLoadFailure {
  constructor(readonly owner: string, readonly failure: unknown) {}
}

function sameRows(a: Reminder[] | null, b: Reminder[]): boolean {
  return a !== null && a.length === b.length && JSON.stringify(a) === JSON.stringify(b);
}

/**
 * Owner-scoped reminder list for one top-level conversation. `null` disables
 * every read (sub-conversations own no reminders).
 */
export function useConversationReminders(conversationId: string | null): ConversationReminders {
  const [ownerId, setOwnerId] = useState(conversationId);
  const [overview, setOverview] = useState<ReminderOverview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [errors, setErrors] = useState<Record<string, string>>(EMPTY);
  const [unconfirmed, setUnconfirmed] = useState<Record<string, UnconfirmedMutation>>(EMPTY);
  const [edit, setEdit] = useState<ReminderEdit | null>(null);
  const [savingOwner, setSavingOwner] = useState<string | null>(null);
  const saving = savingOwner !== null && savingOwner === conversationId;
  const [confirmedChanges, setConfirmedChanges] = useState<Record<string, ConfirmedReminderChange>>(EMPTY);
  const changeEpoch = useRef(0);
  const ownerRef = useRef(conversationId);
  useLayoutEffect(() => { ownerRef.current = conversationId; }, [conversationId]);
  const [refreshVersion, setRefreshVersion] = useState(0);
  if (ownerId !== conversationId) {
    setOwnerId(conversationId);
    setOverview(null);
    setLoadError(null);
    setErrors(EMPTY);
    setUnconfirmed(EMPTY);
    setEdit(null);
    setConfirmedChanges(EMPTY);
  }

  const load = useCallback(async (signal: AbortSignal) => {
    const epoch = refreshVersion;
    const owner = conversationId!;
    try {
      return { overview: await api.listReminders(owner, signal), epoch, owner };
    } catch (failure) {
      throw new OwnedLoadFailure(owner, failure);
    }
  }, [conversationId, refreshVersion]);
  const receive = useCallback(({ overview, epoch, owner }: { overview: ReminderOverview; epoch: number; owner: string }) => {
    if (owner !== ownerRef.current || epoch !== changeEpoch.current) return;
    const rows = overview.reminders;
    // Functional no-op updates let React bail out of the 5s poll when nothing changed.
    setOverview((previous) => (previous?.awaiting_admission === overview.awaiting_admission
      && sameRows(previous.reminders, rows) ? previous : overview));
    setLoadError(null);
    setConfirmedChanges((previous) => (Object.keys(previous).length === 0 ? previous : EMPTY));
    setUnconfirmed((previous) => {
      const kept = Object.entries(previous).filter(([id, pending]) => {
        const saved = rows.find((row) => row.id === id);
        if (!saved) return true;
        if (pending.kind === 'cancel') return saved.state.kind !== 'cancelled';
        if (saved.revision <= pending.revision || saved.state.kind === 'cancelled'
          || saved.timezone !== pending.timezone || reminderLocalInput(saved) !== normalizeReminderLocalInput(pending.local)) return true;
        if (!pending.offset) return !reminderLocalTimeHasUniqueInstant(saved);
        return saved.due_at_us !== Date.parse(`${normalizeReminderLocalInput(pending.local)}${pending.offset}`) * 1000;
      });
      return kept.length === Object.keys(previous).length ? previous : Object.fromEntries(kept);
    });
  }, []);
  const fail = useCallback((tagged: unknown) => {
    const failure = tagged instanceof OwnedLoadFailure ? tagged.failure : tagged;
    if (tagged instanceof OwnedLoadFailure && tagged.owner !== ownerRef.current) return;
    setLoadError(failure instanceof Error ? failure.message : 'Failed to load reminders');
  }, []);
  const refresh = useReminderRefresh(load, receive, fail, conversationId !== null);

  const clearError = useCallback((id: string) => {
    setErrors((previous) => (id in previous ? Object.fromEntries(Object.entries(previous).filter(([key]) => key !== id)) : previous));
  }, []);

  const manage = async (reminder: Reminder, operation: 'cancel' | 'reschedule') => {
    if (conversationId === null) return;
    const owner = conversationId;
    const stillOwner = () => ownerRef.current === owner;
    setSavingOwner(owner);
    clearError(reminder.id);
    setUnconfirmed((previous) => Object.fromEntries(Object.entries(previous).filter(([id]) => id !== reminder.id)));
    let freshReadRequired = false;
    try {
      await api.manageReminder(owner, reminder.id, operation, reminder.revision,
        operation === 'reschedule' && edit ? {
          kind: 'at', local_datetime: normalizeReminderLocalInput(edit.local), timezone: edit.timezone,
          utc_offset: edit.offset.trim() || null,
        } : undefined);
      if (!stillOwner()) return;
      setEdit(null);
      changeEpoch.current += 1;
      freshReadRequired = true;
      setConfirmedChanges((changes) => ({ ...changes, [reminder.id]: operation }));
      setRefreshVersion((version) => version + 1);
    } catch (failure) {
      if (!stillOwner()) return;
      const message = failure instanceof Error ? failure.message : 'request failed';
      if (failure instanceof ApiResponseError && failure.status < 500 && failure.status !== 408) {
        setErrors((previous) => ({ ...previous, [reminder.id]: `Could not ${operation} reminder: ${message}` }));
        if (failure.status === 409) setEdit(null);
      } else {
        const pending: UnconfirmedMutation = operation === 'reschedule' && edit
          ? { kind: 'reschedule', message: `Could not confirm ${operation} reminder: ${message}`,
            revision: reminder.revision, local: edit.local, timezone: edit.timezone, offset: edit.offset.trim() }
          : { kind: 'cancel', message: `Could not confirm ${operation} reminder: ${message}` };
        setUnconfirmed((previous) => ({ ...previous, [reminder.id]: pending }));
        changeEpoch.current += 1;
        freshReadRequired = true;
        setRefreshVersion((version) => version + 1);
      }
    } finally {
      setSavingOwner((current) => (current === owner ? null : current));
      if (!freshReadRequired && stillOwner()) refresh();
    }
  };

  const reminders = overview?.reminders ?? null;
  const current = (reminders ?? []).filter((reminder) => !confirmedChanges[reminder.id]);
  const awaitingAdmission = overview?.awaiting_admission ?? 0;
  const next = current.filter((reminder) => reminder.state.kind === 'scheduled')
    .reduce<Reminder | null>((soonest, reminder) => (soonest && soonest.due_at_us <= reminder.due_at_us ? soonest : reminder), null);
  const wake: ReminderWake = awaitingAdmission > 0 || next ? { kind: 'active', awaitingAdmission, next }
    : loadError !== null ? { kind: 'unknown' }
      : { kind: 'none' };
  const hasPendingOutcome = Object.keys(errors).length > 0 || Object.keys(unconfirmed).length > 0
    || Object.keys(confirmedChanges).length > 0 || edit !== null;

  return {
    reminders, loadError, errors, unconfirmed, confirmedChanges, edit, setEdit, saving,
    manage, clearError, refresh, wake, hasPendingOutcome,
  };
}
