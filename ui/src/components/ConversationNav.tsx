import { useEffect, useMemo } from 'react';
import { PillStrip } from './PillStrip';
import type { PillItem } from './PillStrip';
import { ConversationRail } from './ConversationRail';
import type { RailExpansion } from './ConversationRail';
import { truncateLabel } from '../conversation/conversationChapters';
import { navItemAccessibleName, useConversationNavItems } from './conversationNavItems';
import type { ConversationNavItem, ConversationNavSource } from './conversationNavItems';
import type { ConversationPaneLayout } from '../conversation/conversationPaneLayout';
import './ConversationNav.css';

const STRIP_LAYOUT: ConversationPaneLayout = { nav: 'strip' };

interface ConversationNavProps extends ConversationNavSource, RailExpansion {
  onChaptersReady?: ((count: number) => void) | undefined;
  layout?: ConversationPaneLayout;
}

/**
 * Persistent whole-conversation chapter navigation, rendered as exactly one
 * surface: the top strip or the left rail. Same role on cold load and while
 * streaming; selecting a chapter jumps the virtualized message list to that
 * unit, and the scroll-spy highlights the chapter currently in view.
 */
export function ConversationNav({ onChaptersReady, layout = STRIP_LAYOUT, expandedReplies, onExpandedRepliesChange, ...source }: ConversationNavProps) {
  const items = useConversationNavItems(source);

  useEffect(() => { onChaptersReady?.(items.length); }, [items.length, onChaptersReady]);

  if (items.length === 0) {
    // Holds the rail's column so the first chapter does not shift the transcript.
    return layout.nav === 'rail' ? <div className="conversation-rail-placeholder" /> : null;
  }

  return layout.nav === 'rail'
    ? <ConversationRail items={items} labelLines={layout.labelLines} expandedReplies={expandedReplies} onExpandedRepliesChange={onExpandedRepliesChange} />
    : <ConversationStrip items={items} />;
}

function ConversationStrip({ items }: { items: ConversationNavItem[] }) {
  const pills = useMemo(() => items.map((item): PillItem => {
    const text = truncateLabel(item.text);
    return {
      key: item.key,
      label: item.originLabel === undefined ? text : `${item.originLabel} · ${text}`,
      className: item.className,
      active: item.active,
      ariaLabel: navItemAccessibleName(item, text),
      onClick: item.onSelect,
    };
  }), [items]);
  return (
    <PillStrip
      items={pills}
      navId="conversation-nav"
      trailId="conversation-nav-trail"
      pillClassName="conversation-nav-item"
      arrowClassName="conversation-nav-arrow"
    />
  );
}
