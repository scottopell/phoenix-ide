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
    expect(formatReminderWakeTime(at('2030-01-01T19:30:00Z'), now)).toBe('19:30');
  });

  it('shows the weekday within the next seven days', () => {
    expect(formatReminderWakeTime(at('2030-01-02T08:05:00Z'), now)).toBe('Wed 08:05');
    expect(formatReminderWakeTime(at('2030-01-07T23:59:00Z'), now)).toBe('Mon 23:59');
  });

  it('shows a short date a week or more out, and for an earlier day', () => {
    expect(formatReminderWakeTime(at('2030-01-08T09:00:00Z'), now)).toBe('Jan 8 09:00');
    expect(formatReminderWakeTime(at('2029-12-31T09:00:00Z'), now)).toBe('Dec 31 09:00');
  });

  it('decides the day in the saved timezone, not UTC', () => {
    // 2030-01-02T03:00Z is still Jan 1 (22:00) in New York, which is "today" there.
    expect(formatReminderWakeTime(at('2030-01-02T03:00:00Z', 'America/New_York'), now)).toBe('22:00');
  });
});
