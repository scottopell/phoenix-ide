import { Link, useLocation } from 'react-router-dom';
import type { ConversationLinkState } from './conversationReturnOrigin';

export function ConversationReturnBreadcrumb() {
  const location = useLocation();
  const candidate = (location.state as Partial<ConversationLinkState> | null)?.conversationReturnOrigin;
  if (candidate?.kind !== 'coordinator' || !/^\/global(?:[/?#]|$)/.test(candidate.href)) return null;

  return (
    <div className="conversation-seed-breadcrumb">
      <Link to={candidate.href}>
        {'\u2190'} from: Ember
      </Link>
    </div>
  );
}