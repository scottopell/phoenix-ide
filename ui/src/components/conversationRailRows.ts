import type { ConversationNavItem } from './conversationNavItems';

/** One group of replies: a maximal run of prose stops. */
export interface RailReplyGroup {
  /** Stable while replies are appended. */
  key: string;
  /** Message ids of every reply in the group, in order; never empty. */
  members: readonly [string, ...string[]];
  expanded: boolean;
}

/** `prompt` is the text of the loaded prompt a reply row belongs to. */
export type RailRow =
  | { kind: 'item'; key: string; item: ConversationNavItem; current: boolean; prompt: string | undefined }
  /** Stands for every reply of `group` except its latest. */
  | { kind: 'earlier'; key: string; group: RailReplyGroup; accessibleName: string; count: number; current: boolean; prompt: string | undefined };

function endsGroup(item: ConversationNavItem): boolean {
  return item.kind !== 'prose' || item.followsUnlistedInput;
}

/** Rail-only projection of the shared item model (REQ-CONV-023): folds each
 *  group's earlier replies behind a count row. Reorders and drops nothing. */
export function buildRailRows(items: readonly ConversationNavItem[], expandedReplies: ReadonlySet<string>): RailRow[] {
  const rows: RailRow[] = [];
  const currentIndex = items.findIndex((item) => item.active);
  let prompt: string | undefined;
  let start = 0;
  while (start < items.length) {
    let end = start + 1;
    if (items[start]!.kind === 'prose') {
      while (end < items.length && !endsGroup(items[end]!)) end += 1;
    }
    const run = items.slice(start, end);
    const first = run[0]!;
    if (first.kind === 'boundary' || (first.kind === 'prose' && first.followsUnlistedInput)) prompt = undefined;
    const groupPrompt = first.kind === 'prose' ? prompt : undefined;
    if (first.kind === 'prompt') prompt = first.text;
    const itemRow = (item: ConversationNavItem, offset: number): RailRow =>
      ({ kind: 'item', key: item.key, item, current: start + offset === currentIndex, prompt: groupPrompt });
    const last = run.length - 1;
    if (last > 0) {
      const members = run.map((item) => item.key) as [string, ...string[]];
      const expanded = members.some((member) => expandedReplies.has(member));
      const holdsCurrent = currentIndex >= start && currentIndex < end - 1;
      const key = `earlier:${members[0]}`;
      rows.push({ kind: 'earlier', key, group: { key, members, expanded }, count: last, accessibleName: last === 1 ? '1 earlier reply' : `${last} earlier replies`, current: holdsCurrent && !expanded, prompt: groupPrompt });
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
