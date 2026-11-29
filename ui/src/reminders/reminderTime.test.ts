import { describe, expect, it } from 'vitest';
import type { Reminder } from '../generated/Reminder';
import { formatReminderWakeTime } from './reminderTime';

function at(iso: string, timezone = 'UTC'): Reminder {
  return { id: 'r', product_conversation_id: 'p', text: 't', due_at_us: Date.parse(iso) * 1000,
    timezone, revision: 1, created_at_us: 1, state: { kind: 'scheduled' } };
}

describe('formatReminderWakeTime', () => {
  const now = Date.parse('2030-01-01T12:00:00Z'); // Tuesday

  it('shows only the time of day for later today', () => {
    expect(formatReminderWakeTime(at('2030-01-01T19:30:00Z'), now, 'UTC')).toBe('19:30');
  });

  it('shows the weekday within the next seven days', () => {
    expect(formatReminderWakeTime(at('2030-01-02T08:05:00Z'), now, 'UTC')).toBe('Wed 08:05');
    expect(formatReminderWakeTime(at('2030-01-07T23:59:00Z'), now, 'UTC')).toBe('Mon 23:59');
  });

  it('shows a short date a week or more out, and for an earlier day', () => {
    expect(formatReminderWakeTime(at('2030-01-08T09:00:00Z'), now, 'UTC')).toBe('Jan 8 09:00');
    expect(formatReminderWakeTime(at('2029-12-31T09:00:00Z'), now, 'UTC')).toBe('Dec 31 09:00');
  });

  it('decides the day in the saved timezone, not UTC', () => {
    // 2030-01-02T03:00Z is still Jan 1 (22:00) in New York, which is "today" there.
    expect(formatReminderWakeTime(at('2030-01-02T03:00:00Z', 'America/New_York'), now, 'America/New_York')).toBe('22:00');
  });

  it('appends the saved zone when it differs from the viewer zone', () => {
    // Saved in New York, viewed from UTC: still New York's day and clock, marked EST.
    expect(formatReminderWakeTime(at('2030-01-02T03:00:00Z', 'America/New_York'), now, 'UTC')).toBe('22:00 EST');
    // Same offset under another name is not a different zone for the reader.
    expect(formatReminderWakeTime(at('2030-01-01T19:30:00Z', 'Etc/UTC'), now, 'UTC')).toBe('19:30');
  });

  it('compares zones at the reminder instant across a DST change', () => {
    // Viewed on Saturday 2030-03-09 (EST) for Monday 2030-03-11 09:00 EDT, after the spring-forward.
    const saturday = Date.parse('2030-03-09T17:00:00Z');
    const monday = at('2030-03-11T13:00:00Z', 'America/New_York');
    expect(formatReminderWakeTime(monday, saturday, 'America/New_York')).toBe('Mon 09:00');
    // The marker names the zone in effect at the wake instant (EDT), not at viewing time (EST).
    expect(formatReminderWakeTime(monday, saturday, 'America/Phoenix')).toBe('Mon 09:00 EDT');
    // Toronto shifts with New York, so no marker even though "now" was still EST.
    expect(formatReminderWakeTime(monday, saturday, 'America/Toronto')).toBe('Mon 09:00');
  });
});
