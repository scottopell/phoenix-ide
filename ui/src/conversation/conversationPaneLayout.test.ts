import { describe, expect, it } from 'vitest';
import { RAIL_MIN_PANE_WIDTH, WIDE_MIN_PANE_WIDTH, resolveConversationPaneLayout } from './conversationPaneLayout';

it('pins the specified pane thresholds (REQ-CONV-023)', () => {
  expect(RAIL_MIN_PANE_WIDTH).toBe(756);
  expect(WIDE_MIN_PANE_WIDTH).toBe(1140);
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
