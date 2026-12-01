import './ListRefreshNotice.css';
import { refreshProductConversationList, type ProductConversationListSnapshot } from '../conversation/productConversationList';

/** Says what the list is showing while it cannot be refreshed. */
export function ListRefreshNotice({ list, showsHistory, detailed = false }: {
  list: ProductConversationListSnapshot;
  showsHistory: boolean;
  /** Include the failure; the sidebar has no room for it. */
  detailed?: boolean;
}) {
  if (list.error === null) return null;
  const text = showsHistory && !list.historyLoaded
    ? 'Unable to load closed conversations'
    : list.fromCache
      ? 'Showing cached conversations'
      : list.fresh
        ? 'Showing last loaded conversations'
        : 'Unable to load conversations';
  return (
    <div className="llm-status-banner list-refresh-notice" role="status" title={list.error}>
      <span className="llm-status-banner__text">{detailed ? `${text} — ${list.error}` : text}</span>
      <button type="button" className="llm-status-banner__action" onClick={() => void refreshProductConversationList()}>Retry</button>
    </div>
  );
}
