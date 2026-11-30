import { useMemo, useRef } from 'react';
import { literalDisplayText, proseDisplayText } from './chapterDisplayText';
import { chapterKey } from '../conversation/conversationChapters';
import type { AskState, Chapter, ChapterKind } from '../conversation/conversationChapters';
import type { ConversationHistoryBoundaryView } from '../generated/ConversationHistoryBoundaryView';
import { inputOriginPresentation } from '../conversation/inputOriginPresentation';

const PROSE_TITLE = 'Assistant';
const ASK_TITLE: Record<AskState, string> = {
  pending: 'Question, waiting for an answer',
  answered: 'Question, answered',
  dismissed: 'Question, dismissed',
  closed: 'Question, closed',
};

const ASK_ORIGIN: Record<AskState, string> = {
  pending: 'Question · pending',
  answered: 'Question · answered',
  dismissed: 'Question · dismissed',
  closed: 'Question · closed',
};

function chapterClassName(chapter: Chapter): string | undefined {
  switch (chapter.kind) {
    case 'boundary': return 'boundary';
    case 'prose': return 'assistant';
    case 'ask': return `ask ask-${chapter.state}`;
    case 'prompt': return inputOriginPresentation(chapter.origin).className;
  }
}

export interface ConversationNavSource {
  /** Whole-conversation chapters (prompts + significant prose), in render
   *  order. Derived by `buildConversationChapters` from the same
   *  `historicalUnits` array MessageList feeds to VirtualTranscript. */
  chapters: Chapter[];
  historyBoundaries?: ConversationHistoryBoundaryView[] | undefined;
  onJumpBoundary?: ((messageId: string) => void) | undefined;
  /** `chapterKey` of the chapter currently in view (scroll-spy), or null when
   *  none is resolved. Applies the active styling. */
  activeChapterKey: string | null;
  onJump: (chapter: Chapter) => void;
}

interface NavItemBase {
  key: string;
  /** Chapter text without Markdown syntax, bounded but not surface-truncated. */
  text: string;
  /** Visible provenance shown before the text, when the origin warrants one. */
  originLabel: string | undefined;
  /** Provenance for supplementary presentation; never an opaque identifier. */
  origin: string | undefined;
  accessible:
    /** Provenance spoken before the surface-truncated text. */
    | { kind: 'prefix'; prefix: string }
    /** Complete name that replaces the text (context boundaries). */
    | { kind: 'name'; name: string };
  /** Kept in view by the strip wherever it is scrolled. */
  pinned: boolean;
  className: string | undefined;
  active: boolean;
  onSelect: () => void;
}

/** One navigation stop. Text is display-ready; each surface truncates it. */
export type ConversationNavItem = NavItemBase & (
  | { kind: 'prose'; followsUnlistedInput: boolean }
  | { kind: Exclude<ChapterKind, 'prose'> }
);

/** Chapters are rebuilt while a turn streams; prose already parsed for the
 *  previous list is reused, and prose no longer listed is released. Only prose
 *  is parsed: operator text is shown as typed. */
function useDisplayTexts(chapters: Chapter[]): Map<Chapter, string> {
  const previous = useRef(new Map<string, string>());
  return useMemo(() => {
    const prose = new Map<string, string>();
    const byChapter = new Map<Chapter, string>();
    for (const chapter of chapters) {
      if (chapter.kind !== 'prose') {
        byChapter.set(chapter, literalDisplayText(chapter.label));
        continue;
      }
      const text = prose.get(chapter.label) ?? previous.current.get(chapter.label) ?? proseDisplayText(chapter.label);
      prose.set(chapter.label, text);
      byChapter.set(chapter, text);
    }
    previous.current = prose;
    return byChapter;
  }, [chapters]);
}

/** The single item model shared by the strip and the rail. */
export function useConversationNavItems({ chapters, activeChapterKey, onJump, historyBoundaries, onJumpBoundary }: ConversationNavSource): ConversationNavItem[] {
  const orderByKey = useMemo(() => {
    const ordinals = new Map<string, number>();
    const order = new Map<string, number>();
    for (const boundary of historyBoundaries ?? []) {
      ordinals.set(boundary.predecessor_transcript_row_id, boundary.segment_ordinal);
      ordinals.set(boundary.successor_transcript_row_id, boundary.segment_ordinal + 1);
      order.set(boundary.message_id, boundary.segment_ordinal * 2 + 1);
    }
    for (const chapter of chapters) {
      if (chapter.kind === 'boundary' || chapter.target.kind === 'pending') continue;
      const ordinal = chapter.target.transcriptId ? ordinals.get(chapter.target.transcriptId) : undefined;
      if (ordinal !== undefined) order.set(chapterKey(chapter), ordinal * 2);
    }
    return order;
  }, [chapters, historyBoundaries]);
  // Independent of the active chapter, so scrolling never re-derives text.
  const textByChapter = useDisplayTexts(chapters);
  // Memoized without the active chapter, so scrolling rebuilds no item and
  // unrelated parent re-renders (streaming token churn, heartbeat) build none.
  const inactive = useMemo(
    () => [
      ...(historyBoundaries ?? []).filter((boundary) => !chapters.some((chapter) => chapter.kind === 'boundary' && chapter.messageId === boundary.message_id)).map((boundary): ConversationNavItem => ({
        key: boundary.message_id,
        kind: 'boundary',
        text: `Context ${boundary.segment_ordinal + 1} · load`,
        originLabel: undefined,
        origin: undefined,
        accessible: { kind: 'name', name: `Load context boundary ${boundary.segment_ordinal + 1}` },
        pinned: false,
        className: 'boundary',
        active: false,
        onSelect: () => onJumpBoundary?.(boundary.message_id),
      })),
      ...chapters.map((chapter): ConversationNavItem => {
        const origin = chapter.kind === 'prompt' ? inputOriginPresentation(chapter.origin) : null;
        return {
          key: chapterKey(chapter),
          ...(chapter.kind === 'prose' ? { kind: chapter.kind, followsUnlistedInput: chapter.followsUnlistedInput } : { kind: chapter.kind }),
          text: textByChapter.get(chapter)!,
          origin: chapter.kind === 'boundary' ? undefined : chapter.kind === 'ask' ? ASK_ORIGIN[chapter.state] : origin?.label ?? PROSE_TITLE,
          originLabel: origin && origin.className === 'meta' ? origin.label : undefined,
          accessible: chapter.kind === 'boundary'
            ? { kind: 'name', name: `Context boundary ${(historyBoundaries?.find(boundary => boundary.message_id === chapter.messageId)?.segment_ordinal ?? chapters.filter(candidate => candidate.kind === 'boundary' && candidate.unitIndex < chapter.unitIndex).length) + 1}` }
            : { kind: 'prefix', prefix: chapter.kind === 'ask' ? ASK_TITLE[chapter.state] : origin?.title ?? PROSE_TITLE },
          pinned: chapter.kind === 'ask' && chapter.state === 'pending',
          className: chapterClassName(chapter),
          active: false,
          onSelect: () => chapter.kind === 'boundary' && chapter.messageId && onJumpBoundary
            ? onJumpBoundary(chapter.messageId) : onJump(chapter),
        };
      }),
    ].sort((left, right) => (orderByKey.get(left.key) ?? Number.MAX_SAFE_INTEGER) - (orderByKey.get(right.key) ?? Number.MAX_SAFE_INTEGER)),
    [chapters, onJump, historyBoundaries, onJumpBoundary, orderByKey, textByChapter],
  );
  // Only the active item gets a new identity.
  return useMemo(
    () => activeChapterKey === null ? inactive : inactive.map((item) => item.key === activeChapterKey ? { ...item, active: true } : item),
    [inactive, activeChapterKey],
  );
}

/** Accessible name of a stop given its surface-truncated text. */
export function navItemAccessibleName(item: ConversationNavItem, text: string): string {
  return item.accessible.kind === 'name' ? item.accessible.name : `${item.accessible.prefix}: ${text}`;
}
