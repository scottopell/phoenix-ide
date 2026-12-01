import './ListRefreshNotice.css';
import { useState } from 'react';
import { refreshProductConversationList, type ProductConversationListSnapshot } from '../conversation/productConversationList';

function noticeText(list: ProductConversationListSnapshot, showsHistory: boolean): string {
  if (showsHistory && !list.historyLoaded) return 'Unable to load closed conversations';
  if (list.fromCache) return 'Showing cached conversations';
  return list.fresh ? 'Showing last loaded conversations' : 'Unable to load conversations';
}

/**
 * Says what the list is showing while it cannot be refreshed. The region stays
 * mounted so its changes are announced, and Retry stays in place while it runs
 * so it keeps the focus.
 */
export function ListRefreshNotice({ list, showsHistory }: {
  list: ProductConversationListSnapshot;
  showsHistory: boolean;
}) {
  const [retrying, setRetrying] = useState(false);
  const retry = () => {
    if (retrying) return;
    setRetrying(true);
    void refreshProductConversationList().finally(() => setRetrying(false));
  };
  const shown = list.error !== null || retrying;
  return (
    <div className={shown ? 'list-refresh-notice' : undefined} role="status">
      {shown && (
        <>
          <span className="list-refresh-notice__text">
            {list.error === null ? 'Retrying…' : `${noticeText(list, showsHistory)} — ${list.error}`}
          </span>
          <button type="button" className="list-refresh-notice__retry" aria-disabled={retrying} onClick={retry}>Retry</button>
        </>
      )}
    </div>
  );
}
