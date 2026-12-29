import { Link, useInRouterContext, useLocation } from 'react-router-dom';
import { classifyConversationLink } from './conversationLinks';
import { coordinatorConversationLinkState } from '../components/conversationReturnOrigin';

function RouterBareUrlLink({ href, content }: { href: string; content: string }) {
  const location = useLocation();
  const classified = classifyConversationLink(href, {
    currentPathname: location.pathname,
  });
  if (classified.kind === 'app_route') {
    if (classified.fullReload) {
      return <a href={classified.to} className="text-link">{content}</a>;
    }
    return (
      <Link
        to={classified.to}
        className="text-link"
        state={coordinatorConversationLinkState(
          `${location.pathname}${location.search}${location.hash}`,
          classified.to,
        )}
      >
        {content}
      </Link>
    );
  }
  if (classified.kind === 'external') {
    return (
      <a href={classified.href} target="_blank" rel="noopener noreferrer" className="text-link">
        {content}
      </a>
    );
  }
  return <>{content}</>;
}

export function BareUrlLink({ href, content }: { href: string; content: string }) {
  const inRouter = useInRouterContext();
  if (inRouter) {
    return <RouterBareUrlLink href={href} content={content} />;
  }
  const classified = classifyConversationLink(href);
  if (classified.kind === 'app_route') {
    return <a href={classified.to} className="text-link">{content}</a>;
  }
  if (classified.kind === 'external') {
    return (
      <a href={classified.href} target="_blank" rel="noopener noreferrer" className="text-link">
        {content}
      </a>
    );
  }
  return <>{content}</>;
}
