import { describe, expect, it } from 'vitest';
import { buildConversationChapters } from '../conversation/conversationChapters';
import type { HistoricalUnit } from '../conversation/renderUnits';
import type { InputOrigin, Message } from '../api';
import type { ConversationNavItem } from './conversationNavItems';
import { buildRailRows, toggleReplyGroup } from './conversationRailRows';

type Spec = string;
/** `p1` prompt, `r1` reply, `b1` boundary, `R1` reply after an unlisted input, `*` suffix active. */
function items(specs: Spec[]): ConversationNavItem[] {
  return specs.map((spec) => {
    const active = spec.endsWith('*');
    const key = spec.replace('*', '');
    const base = { key, text: key, originLabel: undefined, origin: undefined, unitIndex: undefined, accessible: { kind: 'name' as const, name: key }, className: undefined, active, onSelect: () => {} };
    if (key[0] === 'p') return { ...base, kind: 'prompt' as const };
    if (key[0] === 'b') return { ...base, kind: 'boundary' as const };
    return { ...base, kind: 'prose' as const, followsUnlistedInput: key[0] === 'R' };
  });
}
const NONE: ReadonlySet<string> = new Set();
function show(specs: Spec[], expanded = NONE): string[] {
  return buildRailRows(items(specs), expanded).map((row) =>
    `${row.kind === 'earlier' ? `${row.count} earlier${row.group.expanded ? ' open' : ''}` : row.key}${row.current ? '*' : ''}`);
}

describe('buildRailRows', () => {
  it.each<[string, Spec[], string[]]>([
    ['one reply', ['p1', 'r1'], ['p1', 'r1']],
    ['two replies', ['p1', 'r1', 'r2'], ['p1', '1 earlier', 'r2']],
    ['many replies', ['p1', 'r1', 'r2', 'r3', 'r4', 'p2', 'r5'], ['p1', '3 earlier', 'r4', 'p2', 'r5']],
    ['prompts without replies', ['p1', 'p2'], ['p1', 'p2']],
    ['a leading group', ['r1', 'r2', 'p1'], ['1 earlier', 'r2', 'p1']],
    ['a boundary', ['r1', 'r2', 'b1', 'r3', 'r4'], ['1 earlier', 'r2', 'b1', '1 earlier', 'r4']],
    ['an unlisted input', ['p1', 'r1', 'r2', 'R3', 'r4'], ['p1', '1 earlier', 'r2', '1 earlier', 'r4']],
    ['nothing', [], []],
  ])('groups %s', (_name, specs, expected) => {
    expect(show(specs)).toEqual(expected);
  });

  it.each<[Spec[], string[]]>([
    [['p1', 'r1*', 'r2', 'r3'], ['p1', '2 earlier*', 'r3']],
    [['p1', 'r1', 'r2', 'r3*'], ['p1', '2 earlier', 'r3*']],
    [['p1*', 'r1', 'r2'], ['p1*', '1 earlier', 'r2']],
    [['p1', 'r1', 'r2'], ['p1', '1 earlier', 'r2']],
    [['r1*', 'r2*', 'r3*'], ['2 earlier*', 'r3']],
  ])('marks at most one current row for %j', (specs, expected) => {
    expect(show(specs)).toEqual(expected);
  });

  it('marks the chapter itself once its group is expanded', () => {
    expect(show(['r1', 'r2*', 'r3'], new Set(['r1']))).toEqual(['2 earlier open', 'r1', 'r2*', 'r3']);
  });

  it('keeps expansion across append, prepend and re-collapse', () => {
    const group = (specs: Spec[], expanded: ReadonlySet<string>) => {
      const row = buildRailRows(items(specs), expanded).find((candidate) => candidate.kind === 'earlier');
      if (row?.kind !== 'earlier') throw new Error('no group');
      return row.group;
    };
    const expanded = toggleReplyGroup(NONE, group(['p1', 'r3', 'r4'], NONE));
    expect([...expanded]).toEqual(['r3']);
    expect(show(['p1', 'r3', 'r4', 'r5'], expanded)).toEqual(['p1', '2 earlier open', 'r3', 'r4', 'r5']);
    expect(show(['p1', 'r1', 'r2', 'r3', 'r4'], expanded)).toEqual(['p1', '3 earlier open', 'r1', 'r2', 'r3', 'r4']);
    const collapsed = toggleReplyGroup(new Set(['r1', 'r3', 'other']), group(['p1', 'r1', 'r2', 'r3'], expanded));
    expect([...collapsed]).toEqual(['other']);
  });

  it('keeps only the part holding the stored id expanded after a split', () => {
    const expanded = new Set(['r1']);
    expect(show(['r1', 'r2', 'R3', 'r4'], expanded)).toEqual(['1 earlier open', 'r1', 'r2', '1 earlier', 'r4']);
  });
});

describe('followsUnlistedInput', () => {
  const LONG = 'A significant finding. '.repeat(20);
  const message = (id: string, content: unknown, origin?: InputOrigin) => ({
    event_presentation: null, message_id: id, sequence_id: 1, conversation_id: 'c', message_type: 'user', content, created_at: '', ...(origin ? { origin } : {}),
  }) as unknown as Message;
  const reply = (id: string): HistoricalUnit => ({ kind: 'agent_turn', key: id, agent: message(id, [{ type: 'text', text: LONG }]), toolResultsByUseId: new Map(), isFirstInTurn: true });
  const user = (id: string, text: string, origin?: InputOrigin): HistoricalUnit => ({ kind: 'user', key: id, message: message(id, { text }, origin) });
  const skill = (id: string, origin?: InputOrigin): HistoricalUnit => ({ kind: 'skill', key: id, message: message(id, { name: 'x' }, origin) });
  const pending = (id: string, text: string): HistoricalUnit => ({ kind: 'pending_user', key: id, message: { localId: id, text } }) as unknown as HistoricalUnit;
  const flags = (units: HistoricalUnit[]) => buildConversationChapters(units).flatMap((chapter) => chapter.kind === 'prose' ? [chapter.followsUnlistedInput] : []);

  it.each<[string, HistoricalUnit | null, boolean]>([
    ['nothing', null, false],
    ['a skill invocation', skill('s'), true],
    ['a skill invocation by the system', skill('s', { kind: 'system_generated' }), false],
    ['an attachment-only message', user('u', '  '), true],
    ['an attachment-only pending message', pending('u', ''), true],
    ['a sub-agent result', user('u', 'Sub-agent results (1 completed)', { kind: 'system_generated' }), false],
    ['a tracking update', user('u', 'Ember tracking', { kind: 'system_generated' }), false],
    ['a textless machine input', user('u', '', { kind: 'system_generated' }), false],
    ['a reminder', user('u', 'due', { kind: 'scheduled_reminder', reminder_id: 'r' }), false],
    ['a subscription event', user('u', 'event', { kind: 'subscription_event', event_id: 'e' }), false],
    ['a listed prompt', user('u', 'next'), false],
  ])('after %s', (_name, between, expected) => {
    expect(flags([reply('a'), ...(between ? [between] : []), reply('b'), reply('c')])).toEqual([false, expected, false]);
  });

  it('counts from the start of loaded history and is cleared by a later prompt', () => {
    expect(flags([skill('s'), reply('a')])).toEqual([true]);
    expect(flags([skill('s'), user('u', 'go'), reply('a')])).toEqual([false]);
  });
});
