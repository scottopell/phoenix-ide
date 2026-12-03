import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { AlarmClock, CircleHelp } from 'lucide-react';
import type { Reminder } from '../generated/Reminder';
import type { ConversationReminders, ReminderWake } from './useConversationReminders';
import { formatReminderTime, formatReminderWakeTime, reminderLocalInput } from './reminderTime';
import './ReminderWake.css';

const STATE_ORDER = { scheduled: 0, due: 1, cancelled: 2 };
/** Text beyond this (or any multi-line text) is clamped until the row is expanded. */
const LONG_TEXT_CHARS = 120;

function reminderWakeLabel(wake: ReminderWake): string | null {
  switch (wake.kind) {
    case 'none': return null;
    case 'unknown': return 'wake unknown';
    case 'active': return [
      wake.awaitingAdmission > 0 && `${wake.awaitingAdmission} due`,
      wake.next && `next wake ${formatReminderWakeTime(wake.next)}`,
    ].filter(Boolean).join(' · ');
  }
}

function reminderWakeTitle(handle: ConversationReminders): string {
  const { wake } = handle;
  const base = wake.kind === 'active' ? [
    wake.awaitingAdmission > 0 && `${wake.awaitingAdmission} due, awaiting delivery`,
    wake.next && `next wake ${formatReminderWakeTime(wake.next)}`,
  ].filter(Boolean).join('; ')
    : wake.kind === 'unknown' ? 'Reminder state could not be loaded'
      : 'No reminder is scheduled';
  return handle.loadError && handle.reminders !== null ? `${base} — reminders may be out of date` : base;
}

/** Whether the status item has anything to say (or must stay reachable for an action's outcome). */
function reminderWakeVisible(handle: ConversationReminders): boolean {
  return handle.wake.kind !== 'none' || handle.hasPendingOutcome;
}

function hasReminderHistory(handle: ConversationReminders): boolean {
  return handle.reminders?.some((reminder) => reminder.state.kind === 'due') ?? false;
}

/** Polite live region announcing list-load failures; mounted for the conversation's lifetime. */
export function ReminderAnnouncement({ handle }: { handle: ConversationReminders }) {
  const message = handle.reminders !== null ? 'Reminders may be out of date' : 'Reminders not loaded';
  return <span className="reminders-announcement" aria-live="polite" aria-atomic="true">
    {handle.loadError && `Reminder list: ${message}`}
  </span>;
}

function ReminderFetchStatus({ handle }: { handle: ConversationReminders }) {
  if (!handle.loadError) return null;
  const message = handle.reminders !== null ? 'Reminders may be out of date' : 'Reminders not loaded';
  return <div className="reminders-fetch-status">
    <span>{message}</span>
    <button type="button" onClick={handle.refresh}>Retry reminders</button>
    <details><summary>Details</summary><span>{handle.loadError}</span></details>
  </div>;
}

/** Due and scheduled reminders with the owner's management actions. */
export function ReminderList({ handle, readOnly }: { handle: ConversationReminders; readOnly: boolean }) {
  const { reminders, errors, unconfirmed, confirmedChanges, edit, setEdit, saving, manage, clearError } = handle;
  const rows = (reminders ?? [])
    .filter((reminder) => reminder.state.kind !== 'cancelled' || confirmedChanges[reminder.id])
    .toSorted((a, b) => STATE_ORDER[a.state.kind] - STATE_ORDER[b.state.kind] || a.due_at_us - b.due_at_us);
  return <div className="reminder-list"
    data-reminder-revisions={JSON.stringify(rows.map(({ id, revision }) => ({ id, revision })))}>
    <ReminderFetchStatus handle={handle} />
    {Object.entries(errors).map(([id, message]) => <p role="alert" key={id}>{message}</p>)}
    {Object.entries(unconfirmed).map(([id, pending]) => <p role="alert" key={`u-${id}`}>{pending.message}</p>)}
    {reminders !== null && rows.length === 0 && <p className="reminder-list__empty">No upcoming reminders.</p>}
    {rows.length > 0 && <ul>{rows.map((reminder) => <ReminderCard key={reminder.id} reminder={reminder}
      confirmed={confirmedChanges[reminder.id]} readOnly={readOnly} saving={saving}
      editing={edit !== null && edit.reminder.id === reminder.id ? edit : null}
      onReschedule={() => { clearError(reminder.id); setEdit({ reminder, local: reminderLocalInput(reminder), timezone: reminder.timezone, offset: '' }); }}
      onCancel={() => { void manage(reminder, 'cancel'); }}
      onEditChange={setEdit}
      onSave={() => { if (edit) void manage(edit.reminder, 'reschedule'); }} />)}</ul>}
  </div>;
}

function ReminderCard({ reminder, confirmed, readOnly, saving, editing, onReschedule, onCancel, onEditChange, onSave }: {
  reminder: Reminder;
  confirmed: 'cancel' | 'reschedule' | undefined;
  readOnly: boolean;
  saving: boolean;
  editing: ConversationReminders['edit'];
  onReschedule: () => void;
  onCancel: () => void;
  onEditChange: (edit: ConversationReminders['edit']) => void;
  onSave: () => void;
}) {
  const manageable = !confirmed && reminder.state.kind === 'scheduled';
  const readOnlyTitle = readOnly ? 'This conversation is read-only' : undefined;
  const [textExpanded, setTextExpanded] = useState(false);
  const textId = useId();
  const long = reminder.text.length > LONG_TEXT_CHARS || reminder.text.includes('\n');
  return <li className={`reminder-card reminder-card--${reminder.state.kind}`}>
    <span className="reminder-card__state">{confirmed
      ? `${confirmed === 'cancel' ? 'Cancellation' : 'Reschedule'} saved — list not refreshed`
      : reminder.state.kind === 'due' ? 'Deadline reached' : reminder.state.kind === 'cancelled' ? 'Cancelled' : 'Upcoming'}</span>
    <p id={textId} className={long && !textExpanded ? 'reminder-card__text reminder-card__text--clamped' : 'reminder-card__text'}>{reminder.text}</p>
    {long && <button type="button" className="reminder-card__text-toggle" aria-expanded={textExpanded} aria-controls={textId}
      onClick={() => setTextExpanded((value) => !value)}>{textExpanded ? 'Show less' : 'Show full text'}</button>}
    {!confirmed && <time dateTime={new Date(reminder.due_at_us / 1000).toISOString()}>{formatReminderTime(reminder)}</time>}
    {manageable && <div className="reminder-card__actions">
      <button type="button" disabled={saving || readOnly} title={readOnlyTitle} onClick={onReschedule}>Reschedule</button>
      <button type="button" disabled={saving || readOnly} title={readOnlyTitle} onClick={onCancel}>Cancel reminder</button>
    </div>}
    {manageable && editing && !readOnly && <form className="reminder-edit" onSubmit={(event) => { event.preventDefault(); onSave(); }}>
      <label>Local date and time<input required type="datetime-local" step="1" value={editing.local} onChange={(event) => onEditChange({ ...editing, local: event.target.value })} /></label>
      <label>IANA timezone<input required value={editing.timezone} onChange={(event) => onEditChange({ ...editing, timezone: event.target.value })} /></label>
      <label>UTC offset (optional)<input placeholder="e.g. -04:00" value={editing.offset} onChange={(event) => onEditChange({ ...editing, offset: event.target.value })} /></label>
      <span>For a time that occurs twice, choose the UTC offset shown in the validation message.</span>
      <div className="reminder-card__actions"><button type="submit" disabled={saving}>Save reminder time</button><button type="button" disabled={saving} onClick={() => onEditChange(null)}>Dismiss</button></div>
    </form>}
  </li>;
}

function focusFirstControl(dialog: HTMLElement | null) {
  const first = dialog?.querySelector<HTMLElement>('button:not([disabled]), summary, input:not([disabled]), [href]');
  (first ?? dialog)?.focus();
}

function wakeClass(handle: ConversationReminders): string {
  return [
    'statebar-reminder',
    `statebar-reminder--${handle.wake.kind}`,
    handle.wake.kind === 'active' && handle.wake.awaitingAdmission > 0 ? 'statebar-reminder--due' : '',
    handle.loadError ? 'statebar-reminder--stale' : '',
  ].filter(Boolean).join(' ');
}

/** Desktop status item: one compact wake summary that opens the reminder list in a popover. */
export function ReminderWakeStatus({ handle, readOnly }: { handle: ConversationReminders; readOnly: boolean }) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const popoverId = useId();
  const focusInside = useRef(false);
  useEffect(() => {
    if (!open) return;
    const onPointer = (event: PointerEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) {
        focusInside.current = false;
        setOpen(false);
      }
    };
    document.addEventListener('pointerdown', onPointer);
    return () => document.removeEventListener('pointerdown', onPointer);
  }, [open]);
  useEffect(() => {
    if (open) focusFirstControl(dialogRef.current);
  }, [open]);
  useLayoutEffect(() => {
    // A focused control that unmounts (a confirmed cancel) drops focus to <body>, and a disabled
    // one swallows keys; either way Escape no longer reaches the popover, so refocus inside it.
    if (!open || !focusInside.current) return;
    const active = document.activeElement;
    const stranded = !active || active === document.body
      || (dialogRef.current?.contains(active) === true && active.matches(':disabled'));
    if (stranded) focusFirstControl(dialogRef.current);
  });
  const showWake = reminderWakeVisible(handle);
  if (!open && !showWake && !hasReminderHistory(handle)) return null;
  const label = showWake ? reminderWakeLabel(handle.wake) ?? 'reminders' : 'Reminder history';
  const close = (returnFocus: boolean) => {
    focusInside.current = false;
    setOpen(false);
    if (returnFocus) triggerRef.current?.focus();
  };
  return <div className="statebar-reminder-anchor" ref={rootRef}
    onKeyDown={(event) => {
      if (!open || event.defaultPrevented || event.key !== 'Escape') return;
      // The global Escape shortcut listens on window; this Escape belongs to the popover.
      event.preventDefault();
      event.stopPropagation();
      close(true);
    }}
    onFocus={() => { focusInside.current = true; }}
    onBlur={(event) => {
      // A null relatedTarget is focus lost to removal (e.g. a cancelled row's button), not a move away.
      const next = event.relatedTarget as Node | null;
      if (next && !event.currentTarget.contains(next)) {
        focusInside.current = false;
        if (open) setOpen(false);
      }
    }}>
    <button ref={triggerRef} type="button" className={wakeClass(handle)} aria-expanded={open}
      aria-controls={open ? popoverId : undefined} aria-haspopup="dialog"
      aria-label={showWake ? undefined : label} title={showWake ? reminderWakeTitle(handle) : label}
      onClick={() => (open ? close(false) : setOpen(true))}>
      <AlarmClock size={14} aria-hidden="true" />
      {showWake && <span>{label}</span>}
    </button>
    {open && <div ref={dialogRef} id={popoverId} role="dialog" aria-label="Reminders" tabIndex={-1}
      className="statebar-reminder-popover">
      <ReminderList handle={handle} readOnly={readOnly} />
    </div>}
  </div>;
}

export function ReminderWakeGlyph({ handle, iconOnly }: { handle: ConversationReminders; iconOnly: boolean }) {
  const { wake } = handle;
  if (!reminderWakeVisible(handle)) return null;
  const className = `${wakeClass(handle)} statebar-reminder--glyph`;
  const title = reminderWakeTitle(handle);
  if (iconOnly) {
    const Icon = handle.loadError ? CircleHelp : AlarmClock;
    const label = wake.kind === 'none' ? 'Reminder details' : title;
    return <span className={className} title={label} role="img" aria-label={label}>
      <Icon size={14} aria-hidden="true" />
    </span>;
  }
  const text = wake.kind === 'active' ? [
    wake.awaitingAdmission > 0 && `${wake.awaitingAdmission} due`,
    wake.next && formatReminderWakeTime(wake.next),
  ].filter(Boolean).join(' · ') : wake.kind === 'unknown' ? '?' : 'reminders';
  return <span className={className} title={title}>
    <AlarmClock size={14} aria-hidden="true" />
    <span>{text}</span>
  </span>;
}

/** Mobile expanded drawer section holding the reminder list. */
export function ReminderDrawerSection({ handle, readOnly }: { handle: ConversationReminders; readOnly: boolean }) {
  if (!reminderWakeVisible(handle) && !hasReminderHistory(handle)) return null;
  return <section className="statebar-mobile-section statebar-mobile-section--reminders" aria-label="Reminders">
    <div className="statebar-reminder-drawer-heading">
      <AlarmClock size={16} aria-hidden="true" />
      <span>{reminderWakeLabel(handle.wake) ?? (handle.hasPendingOutcome ? 'Reminders' : 'Reminder history')}</span>
    </div>
    <ReminderList handle={handle} readOnly={readOnly} />
  </section>;
}
