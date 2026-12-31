import { useRef, useState } from 'react';
import { copyToClipboard } from '../utils/clipboard';
import './ConversationCopyActions.css';

export function ConversationCopyActions({ id, title }: { id: string; title: string }) {
  const [feedback, setFeedback] = useState('');
  const attempt = useRef(0);
  const actions = [
    ['Copy link', `${window.location.origin}/c/${encodeURIComponent(id)}`],
    ['Copy title', title],
    ['Copy UUID', id],
    ['Copy reference', `@conv:${id}`],
    ['Copy Mac deep link', `phoenix://conversation/${encodeURIComponent(id)}?origin=${encodeURIComponent(window.location.origin)}`],
  ] as const;

  return (
    <div className="conversation-copy-actions">
      {actions.map(([label, value]) => (
        <button key={label} type="button" onClick={async (event) => {
          event.stopPropagation();
          const request = ++attempt.current;
          setFeedback('');
          const copied = await copyToClipboard(value, undefined, event.currentTarget.parentElement ?? undefined);
          if (request === attempt.current) setFeedback(copied ? 'Copied.' : 'Could not copy.');
        }}>{label}</button>
      ))}
      <div role="status">{feedback}</div>
    </div>
  );
}
