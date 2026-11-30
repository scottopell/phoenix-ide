import { useLocation, useNavigate } from 'react-router-dom';
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { VirtualTranscriptRange } from './VirtualTranscript';
import { MessageList, type MessageListHandle } from './MessageList';
import { ConversationNav } from './ConversationNav';
import { resolveActiveChapterKey } from './conversationNavSpy';
import type { Chapter, ChapterTarget } from '../conversation/conversationChapters';
import type { RestoreBasis } from '../conversation/historyExpansion';
import { resolveConversationPaneLayout } from '../conversation/conversationPaneLayout';
import { usePublishConversationMarginSlot } from '../contexts/ConversationMarginSlotContext';
import { useIsDesktop, useIsWideDesktop } from '../hooks/useMediaQuery';
import { useScopedState } from '../hooks/useScopedState';
import { usePanePress } from '../hooks/usePanePress';
import { usePaneWidth } from '../hooks/usePaneWidth';
import './ConversationNavStack.css';
import type { ConversationHistoryBoundaryView } from '../generated/ConversationHistoryBoundaryView';

const NO_CHAPTERS: Chapter[] = [];
const NO_EXPANDED_REPLIES: ReadonlySet<string> = new Set();

/** Everything MessageList accepts, minus the wiring this stack owns
 *  (`onVisibleRangeChange`, `onChaptersChange`, and the imperative ref). */
type StackProps = Omit<
  React.ComponentProps<typeof MessageList>,
  'onVisibleRangeChange' | 'onChaptersChange' | 'marginSlot' | 'ref'
> & { historyBoundaries?: ConversationHistoryBoundaryView[]; onViewChaptersReady?: ((count: number) => void) | undefined };

/**
 * Coordinates the conversation nav surface with the virtualized message list.
 * Owns the imperative `MessageListHandle` ref (so a chapter click can jump to an
 * off-screen, unmounted row via `scrollToIndex`), the chapter list (built
 * inside MessageList from the canonical `historicalUnits`), and the scroll-spy
 * active index. Renders the nav as a strip above the list or, when the pane is
 * wide enough, as a rail beside it with a right margin slot in the scroller.
 */
export const ConversationNavStack = memo(function ConversationNavStack(props: StackProps) {
  const { onLoadOlderMessages, onUpdateOlderMessagesRestore, historyBoundaries, onViewChaptersReady, ...listProps } = props;
  const location = useLocation();
  const navigate = useNavigate();
  const sourceToolId = new URLSearchParams(location.search).get('source_tool');
  let sourceCallTarget: { messageId: string; toolUseId: string } | null = null;
  if (sourceToolId && location.hash.startsWith('#message-')) {
    try { sourceCallTarget = { messageId: decodeURIComponent(location.hash.slice(9)), toolUseId: sourceToolId }; } catch { /* Invalid external locator is not a navigation target. */ }
  }
  const [pane, setPane] = useState<HTMLElement | null>(null);
  usePanePress(pane);
  const isDesktop = useIsDesktop();
  const isWideDesktop = useIsWideDesktop();
  const layout = resolveConversationPaneLayout(
    isWideDesktop ? 'desktop-wide' : isDesktop ? 'desktop-narrow' : 'compact',
    usePaneWidth(pane),
  );
  const margin = layout.nav === 'rail' ? layout.margin : null;
  const [marginElement, setMarginElement] = useState<HTMLElement | null>(null);
  const publishMarginSlot = usePublishConversationMarginSlot();
  useEffect(() => {
    if (!publishMarginSlot || !margin || !marginElement) return undefined;
    publishMarginSlot({ kind: margin, element: marginElement });
    return () => publishMarginSlot(null);
  }, [margin, marginElement, publishMarginSlot]);
  const marginSlot = useMemo(
    () => margin ? <div ref={setMarginElement} className="conversation-margin-slot" data-conversation-margin={margin} /> : null,
    [margin],
  );
  // Published on the page so the composer, which is not a descendant of the
  // pane, shares the reading column's insets.
  useLayoutEffect(() => {
    const host = pane?.closest<HTMLElement>('[data-conversation-layout-root]') ?? pane;
    if (!host || layout.nav !== 'rail') return undefined;
    host.style.setProperty('--conversation-inset-start', `${layout.railWidth}px`);
    host.style.setProperty('--conversation-inset-end', `${layout.marginWidth}px`);
    return () => {
      host.style.removeProperty('--conversation-inset-start');
      host.style.removeProperty('--conversation-inset-end');
    };
  }, [pane, layout]);
  // Held here because the rail unmounts on a rail/strip swap.
  const [expandedReplies, setExpandedReplies] = useScopedState(listProps.conversationId, NO_EXPANDED_REPLIES);
  const listRef = useRef<MessageListHandle>(null);
  const [publishedChapters, setChapters] = useState<Chapter[] | null>(null);
  const chapters = publishedChapters ?? NO_CHAPTERS;
  // Chapters arrive after the range that displays them, and nothing need move
  // afterwards, so each resolves against the latest of the other.
  const visibleRef = useRef<{ conversationId: string | undefined; range: VirtualTranscriptRange } | null>(null);
  const conversationId = listProps.conversationId;
  const [activeChapterKey, setActiveChapterKey] = useScopedState<string | null>(conversationId, null);

  // Keep the latest chapters for the range callback without re-binding it.
  const chaptersRef = useRef<Chapter[]>(chapters);
  chaptersRef.current = chapters;

  const handleChaptersChange = useCallback((next: Chapter[]) => {
    setChapters(next);
    const visible = visibleRef.current;
    if (visible !== null && visible.conversationId === conversationId) setActiveChapterKey(resolveActiveChapterKey(next, visible.range));
  }, [conversationId, setActiveChapterKey]);

  const handleVisibleRangeChange = useCallback((range: VirtualTranscriptRange) => {
    visibleRef.current = { conversationId, range };
    const next = resolveActiveChapterKey(chaptersRef.current, range);
    setActiveChapterKey((prev) => (prev === next ? prev : next));
  }, [conversationId, setActiveChapterKey]);

  const selectChapterTarget = useCallback((target: ChapterTarget) => {
    const query = new URLSearchParams(location.search);
    query.delete('source_tool');
    if (target.kind === 'pending') query.delete('source_transcript');
    else if (target.transcriptId && (historyBoundaries !== undefined || query.has('source_transcript'))) query.set('source_transcript', target.transcriptId);
    const state: Record<string, unknown> = { ...location.state };
    if (target.kind === 'pending') state['chapterSelection'] = 'pending';
    else delete state['chapterSelection'];
    navigate({ pathname: location.pathname, search: query.toString(), hash: target.kind === 'persisted' ? `#message-${encodeURIComponent(target.messageId)}` : '' }, {
      state,
    });
  }, [historyBoundaries, location.pathname, location.search, location.state, navigate]);

  const handleJump = useCallback((chapter: Chapter) => {
    onUpdateOlderMessagesRestore?.({ kind: 'reader_viewport' });
    const target = chapter.kind === 'boundary' ? { kind: 'persisted' as const, messageId: chapter.messageId, transcriptId: chapter.transcriptId } : chapter.target;
    selectChapterTarget(target);
    if (target.kind === 'pending') listRef.current?.scrollToUnitIndex(chapter.unitIndex);
  }, [selectChapterTarget, onUpdateOlderMessagesRestore]);

  const handleJumpBoundary = useCallback((messageId: string) => {
    const loaded = chaptersRef.current.find((chapter) => chapter.kind === 'boundary' && chapter.messageId === messageId);
    const transcriptId = loaded?.kind === 'boundary' ? loaded.transcriptId : historyBoundaries?.find((candidate) => candidate.message_id === messageId)?.predecessor_transcript_row_id;
    selectChapterTarget({ kind: 'persisted', messageId, transcriptId });
  }, [historyBoundaries, selectChapterTarget]);

  const handleLoadOlderMessages = useCallback(async (restoreBasis?: RestoreBasis) => {
    if (!onLoadOlderMessages) return;
    const list = listRef.current;
    return onLoadOlderMessages(
      restoreBasis ?? (list ? list.captureHistoryRestoreBasis() : undefined),
    );
  }, [onLoadOlderMessages]);

  return (
    <div ref={setPane} className="conversation-panes" data-nav-surface={layout.nav}>
      <ConversationNav
        layout={layout}
        expandedReplies={expandedReplies}
        onExpandedRepliesChange={setExpandedReplies}
        chapters={chapters}
        activeChapterKey={activeChapterKey}
        onJump={handleJump}
        historyBoundaries={historyBoundaries}
        onChaptersReady={publishedChapters === null ? undefined : onViewChaptersReady}
        onJumpBoundary={handleJumpBoundary}
      />
      <MessageList
        ref={listRef}
        {...listProps}
        marginSlot={marginSlot}
        sourceCallTarget={sourceCallTarget}
        onLoadOlderMessages={onLoadOlderMessages ? handleLoadOlderMessages : undefined}
        onUpdateOlderMessagesRestore={onUpdateOlderMessagesRestore}
        onChaptersChange={handleChaptersChange}
        onVisibleRangeChange={handleVisibleRangeChange}
      />
    </div>
  );
});
