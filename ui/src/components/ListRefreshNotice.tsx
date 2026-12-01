import './ListRefreshNotice.css';
import { retryProductConversationList, type ProductConversationListSnapshot } from '../conversation/productConversationList';

function noticeText(list: ProductConversationListSnapshot, showsHistory: boolean): string {
  if (showsHistory && !list.historyLoaded) return 'Unable to load closed conversations';
  if (list.fromCache) return 'Showing cached conversations';
  return list.fresh ? 'Showing last loaded conversations' : 'Unable to load conversations';
}

/**
 * Says what the list is showing while it cannot be refreshed. The region stays
 * mounted so a failure is announced, and holds only the text, which does not
 * change while a refresh runs. Retry stays in place so it keeps the focus.
 */
export function ListRefreshNotice({ list, showsHistory }: {
  list: ProductConversationListSnapshot;
  showsHistory: boolean;
}) {
  const failed = list.error !== null;
  return (
    <div className={failed ? 'list-refresh-notice' : undefined}>
      <span className="list-refresh-notice__text" role="status">
        {/* A repeated failure reads the same, so each retry's outcome is a new node. */}
        {list.retryOutcome && (
          <span key={list.retryOutcome.attempt} className="list-refresh-notice__outcome">
            {list.retryOutcome.succeeded ? 'Conversations refreshed.' : 'Retry failed. '}
          </span>
        )}
        {failed ? `${noticeText(list, showsHistory)} — ${list.error}` : null}
      </span>
      {failed && (
        <button type="button" className="list-refresh-notice__retry" aria-disabled={list.retrying} onClick={retryProductConversationList}>
          {list.retrying ? 'Retrying…' : 'Retry'}
        </button>
      )}
    </div>
  );
}
