import './ConversationTrailButtons.css';
import { useConversationTrail, type TrailChat, type TrailStop } from '../conversation/conversationTrail';
import { useStepConversationTrail } from '../hooks/useConversationTrailRouting';
import { formatShortcut } from '../utils';

interface ConversationTrailButtonsProps {
  /** Display name of a chat, or null when the list does not hold it. */
  nameOf: (chat: TrailChat) => string | null;
}

export function ConversationTrailButtons({ nameOf }: ConversationTrailButtonsProps) {
  const { back, forward } = useConversationTrail();
  const step = useStepConversationTrail();
  const previous = back.at(-1);
  const next = forward[0];
  const title = (verb: string, stop: TrailStop | undefined, key: string) => {
    const destination = stop ? ` to ${nameOf(stop.chat) ?? 'conversation'}` : '';
    return `${verb}${destination} (${formatShortcut(key)})`;
  };

  return (
    <div className="conversation-trail-buttons" role="group" aria-label="Conversation history">
      <button
        type="button"
        className="sidebar-icon-btn"
        onClick={() => step('back')}
        disabled={!previous}
        title={title('Back', previous, 'Ctrl+[')}
        aria-label="Back to previous conversation"
      >
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M19 12H5M12 19l-7-7 7-7" />
        </svg>
      </button>
      <button
        type="button"
        className="sidebar-icon-btn"
        onClick={() => step('forward')}
        disabled={!next}
        title={title('Forward', next, 'Ctrl+]')}
        aria-label="Forward to next conversation"
      >
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M5 12h14M12 5l7 7-7 7" />
        </svg>
      </button>
    </div>
  );
}
