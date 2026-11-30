import { describe, expect, it } from 'vitest';
import { RAIL_MIN_PANE_WIDTH, WIDE_MIN_PANE_WIDTH, resolveConversationPaneLayout } from './conversationPaneLayout';

it('pins the specified pane thresholds (REQ-CONV-023)', () => {
  expect(RAIL_MIN_PANE_WIDTH).toBe(756);
  expect(WIDE_MIN_PANE_WIDTH).toBe(1260);
});

describe('resolveConversationPaneLayout', () => {
  it.each([
    ['compact', 4000, 'strip'],
    ['desktop-wide', null, 'strip'],
    ['desktop-narrow', RAIL_MIN_PANE_WIDTH - 1, 'strip'],
    ['desktop-wide', RAIL_MIN_PANE_WIDTH - 1, 'strip'],
    ['desktop-narrow', RAIL_MIN_PANE_WIDTH, 'gutter'],
    ['desktop-narrow', 4000, 'gutter'],
    ['desktop-wide', WIDE_MIN_PANE_WIDTH - 1, 'gutter'],
    ['desktop-wide', WIDE_MIN_PANE_WIDTH, 'cards'],
  ] as const)('%s viewport with pane %s resolves to %s', (tier, width, expected) => {
    const layout = resolveConversationPaneLayout(tier, width);
    expect(layout.nav === 'strip' ? 'strip' : layout.margin).toBe(expected);
    if (layout.nav === 'rail') expect(layout.railWidth).toBe(layout.margin === 'cards' ? 180 : 150);
  });
});

it('changes to cards between a 1259 and a 1260px pane, with the same message width on both sides', () => {
  const content = (pane: number) => {
    const layout = resolveConversationPaneLayout('desktop-wide', pane);
    if (layout.nav !== 'rail') throw new Error('expected a rail');
    // 24px of pane padding and two 8px scrollbar gutters, capped at 800px.
    return [layout.margin, Math.min(800, pane - layout.railWidth - layout.marginWidth - 24 - 16)];
  };
  expect(content(1259)).toEqual(['gutter', 800]);
  expect(content(1260)).toEqual(['cards', 800]);
});
