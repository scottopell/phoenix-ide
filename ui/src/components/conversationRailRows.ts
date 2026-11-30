import type { ConversationNavItem } from './conversationNavItems';

/** One group of replies: a maximal run of prose stops. */
export interface RailReplyGroup {
  /** Stable while replies are appended. */
  key: string;
  /** Message ids of every reply in the group, in order; never empty. */
  members: readonly [string, ...string[]];
  expanded: boolean;
}

export type RailRow =
  | { kind: 'item'; key: string; item: ConversationNavItem; current: boolean }
  /** Stands for every reply of `group` except its latest. */
  | { kind: 'earlier'; key: string; group: RailReplyGroup; count: number; current: boolean };

function endsGroup(item: ConversationNavItem): boolean {
  return item.kind !== 'prose' || item.followsUnlistedInput;
}

/** Rail-only projection of the shared item model (REQ-CONV-023): folds each
 *  group's earlier replies behind a count row. Reorders and drops nothing. */
export function buildRailRows(items: readonly ConversationNavItem[], expandedReplies: ReadonlySet<string>): RailRow[] {
  const rows: RailRow[] = [];
  const currentIndex = items.findIndex((item) => item.active);
  let start = 0;
  while (start < items.length) {
    let end = start + 1;
    if (items[start]!.kind === 'prose') {
      while (end < items.length && !endsGroup(items[end]!)) end += 1;
    }
    const run = items.slice(start, end);
    const itemRow = (item: ConversationNavItem, offset: number): RailRow =>
      ({ kind: 'item', key: item.key, item, current: start + offset === currentIndex });
    const last = run.length - 1;
    if (last > 0) {
      const members = run.map((item) => item.key) as [string, ...string[]];
      const expanded = members.some((member) => expandedReplies.has(member));
      const holdsCurrent = currentIndex >= start && currentIndex < end - 1;
      const key = `earlier:${members[0]}`;
      rows.push({ kind: 'earlier', key, group: { key, members, expanded }, count: last, current: holdsCurrent && !expanded });
      if (expanded) rows.push(...run.slice(0, last).map(itemRow));
    }
    rows.push(itemRow(run[last]!, last));
    start = end;
  }
  return rows;
}

/** Expanding stores the group's first reply; collapsing forgets every member,
 *  so a group stays expanded however it grows. */
export function toggleReplyGroup(expandedReplies: ReadonlySet<string>, group: RailReplyGroup): ReadonlySet<string> {
  const next = new Set(expandedReplies);
  if (group.expanded) for (const member of group.members) next.delete(member);
  else next.add(group.members[0]);
  return next;
}
