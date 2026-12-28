const EMPTY_TOOL_IDS: readonly string[] = [];

import { conversationProjectionSessionMatches } from './viewer-find/projectionSession';
import { observeOwningAnchor, type ViewAnchorIntent, type ViewAnchorProbe, type ViewAnchorTerminal } from '../hooks/conversationViewAnchorProbe';
import {
  memo,
  useState,
  useRef,
  useCallback,
  useMemo,
  useEffect,
  useLayoutEffect,
  forwardRef,
  useImperativeHandle,
} from 'react';
import { inputOriginPresentation } from '../conversation/inputOriginPresentation';
import { useDensity } from '../hooks/useDensity';
import { useLiveBashProgressForToolIds, useSubAgentActivity } from '../conversation';
import {
  FindBar,
  activeSessionMatchIndex,
  buildConversationSearchProjection,
  createSurfaceKey,
  useFindSession,
  useViewerFindKeyboardShortcut,
  type ConversationFragmentRevealTarget,
  type ConversationSearchMatchTarget,
  type FindSessionCommand,
} from './viewer-find';
import { useFocusScope, useFocusScopeCommands } from '../hooks/useFocusScope';
import {
  GESTURE_STALE_MS,
  VirtualTranscript,
  type VirtualTranscriptHandle,
  type VirtualTranscriptPhysicalSnapshot,
  type VirtualTranscriptRange,
  type VirtualTranscriptRangeChange,
} from './VirtualTranscript';
import type { Message, ConversationState } from '../api';
import { CompletedContinuationBoundary } from './ContextExhaustedHandoff';
import type { PendingUserMessage } from '../hooks';
import {
  UserMessage,
  QueuedUserMessage,
  AgentMessage,
  ToolOnlyAgentTurnGroup,
  type AgentTextRevealRequest,
  type ConversationHighlight,
  SubAgentStatus,
  SkillCommandText,
  formatMessageTime,
  renderHighlightedText,
} from './MessageComponents';
import { StreamingMessage } from './StreamingMessage';
import { RenderProfiler } from '../dev/renderProfiler';
import { MessageContextMenu } from './MessageContextMenu';
import { InlineMessageReaction, type ReactionDraftDestination } from './InlineMessageReaction';
import { restoreReactionRange } from './reactionRange';
import { useReactionSourceReturn } from './useReactionSourceReturn';
import { MessageReviewEnabledContext } from './MessageReviewAction';
import { FilePathContextMenu } from './FilePathContextMenu';
import { useStreamingBuffer } from '../conversation/useConversationAtom';
import { getToolActivity, type ToolActivity } from '../conversation/toolActivity';
import {
  buildHistoricalUnits,
  findHistoricalUnitIndexByMessageId,
  findHistoricalUnitLocationByMessageId,
  buildTailUnits,
  agentTurnsInHistoricalUnit,
  type HistoricalUnit,
  type TailUnit,
  type RenderUnit,
  type SubAgentStatusData,
} from '../conversation/renderUnits';
import {
  buildConversationChapters,
  collectQuestionResolutions,
  type Chapter,
} from '../conversation/conversationChapters';
import {
  SETTLE_WATCH_INTERVAL_MS,
  initialScrollMachineState,
  reduceScrollMachine,
  type ScrollEffect,
  type ScrollEvent,
  type ScrollMachineState,
  type ScrollSnapshot,
  type TailActivity,
} from '../conversation/scrollMachine';
import type { HistoryView, RestoreBasis } from '../conversation/historyExpansion';
import {
  initialTranscriptPositioningState,
  reduceTranscriptPositioning,
  transcriptPositioningCommandKey,
  type TranscriptPositioningCompletion,
  type TranscriptPositioningEffect,
  type TranscriptPositioningEvent,
  type TranscriptPositioningInput,
} from '../conversation/transcriptPositioning';
import { OwnedTouchTargets, type OwnedTouchStop } from './ownedTouchTarget';
import { findConversationFragmentElement } from './viewer-find/conversationFragmentElement';
import './MessageList.css';


const ChevronRight = () => (
  <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <polyline points="9 18 15 12 9 6" />
  </svg>
);
const ChevronDown = () => (
  <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <polyline points="6 9 12 15 18 9" />
  </svg>
);

const RESTORE_OFFSET_TOLERANCE_PX = 2;

function isTextEntry(element: HTMLElement): boolean {
  const tag = element.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || element.isContentEditable;
}

/** Elements that activate on Space, so Space does not reach the scroller.
 *  A link is deliberately absent: Enter follows a link, Space pages past it. */
const SPACE_ACTIVATED = 'button, select, summary, input, [role="button"], [role="checkbox"], [role="switch"], [role="radio"], [role="menuitem"], [role="tab"], [role="option"]';

function consumesSpace(element: HTMLElement): boolean {
  return element.closest(SPACE_ACTIVATED) !== null;
}

/** Whether the reader is the one who put the viewport where it is. Reading is
 *  one such state; so is a navigation they have taken over, which is what the
 *  user-returning phase records. A command still positioning is not — that
 *  movement is the command's own (REQ-MLRU-014). */
function readerMovedViewport(machine: ScrollMachineState): boolean {
  if (machine.kind !== 'live') return false;
  return machine.follow.kind === 'reading'
    || (machine.follow.kind === 'navigating' && machine.follow.phase === 'user-returning');
}

/** A scroller reports positions outside its own scrollable range during
 *  overscroll. Snapshots are built here so none of them can carry one. */
function clampScrollTop(scrollTop: number, element: HTMLElement): number {
  const maxScrollTop = Math.max(0, element.scrollHeight - element.clientHeight);
  return Math.min(Math.max(scrollTop, 0), maxScrollTop);
}

function snapshotOf(element: HTMLElement): ScrollSnapshot {
  return {
    scrollHeight: element.scrollHeight,
    scrollTop: clampScrollTop(element.scrollTop, element),
    clientHeight: element.clientHeight,
  };
}

/** Withheld while the user owns the viewport: a follow mode that holds
 *  position, or a touch that has moved, which takes ownership from the
 *  movement itself rather than from a scroll event (REQ-MLRU-014). */
function tailFollowGranted(state: ScrollMachineState): boolean {
  if (state.kind !== 'live' && state.kind !== 'mount-rescue') return true;
  if (state.gesture.kind === 'touch' && state.gesture.moved) return false;
  if (state.kind === 'mount-rescue') return true;
  return state.follow.kind === 'following' || state.follow.kind === 'returning-to-tail';
}

function historyViewKey(view: HistoryView): string {
  return `${view.conversationId}:${view.generation}:${view.transcriptGeneration}`;
}

function scheduleDeferred(callback: () => void): () => void {
  let cancelled = false;
  queueMicrotask(() => {
    if (!cancelled) callback();
  });
  return () => {
    cancelled = true;
  };
}

const MessageSquareIcon = () => (
  <svg width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
  </svg>
);

interface MessageListProps {
  /** Positioned column rendered inside the transcript's scroll content. */
  marginSlot?: React.ReactNode;
  sourceCallTarget?: { messageId: string; toolUseId: string } | null;
  messages: Message[];
  streamingRequestId: string | null;
  pendingMessages: PendingUserMessage[];
  convState: ConversationState;
  onRetry: (localId: string) => void;
  onCancelSteering?: ((localId: string) => void) | undefined;
  onOpenFile: ((filePath: string, modifiedLines: Set<number>, firstModifiedLine: number) => void) | undefined;
  systemPrompt?: string | undefined;
  systemPromptError?: boolean | undefined;
  systemPromptLoading?: boolean | undefined;
  onSystemPromptExpand?: (() => void) | undefined;
  conversationId?: string | undefined;
  slug?: string | undefined;
  filePathRootDir?: string | undefined;
  workScopeKey?: string | undefined;
  enableMessageSidepanel?: boolean | undefined;
  enableMessageFullscreen?: boolean | undefined;
  reactionScopeKey?: string | undefined;
  reactionDestination?: ReactionDraftDestination | undefined;
  /** Scroll-spy: the inclusive range of `historicalUnits`/virtual transcript item
   *  indices currently rendered. Fired as the user scrolls. The conversation nav
   *  uses it to highlight the active chapter. */
  onVisibleRangeChange?: ((range: VirtualTranscriptRange) => void) | undefined;
  /** Conversation chapters derived from the SAME `historicalUnits` array this
   *  list feeds to the virtual transcript. MessageList owns the build, so the
   *  chapter `unitIndex` values are guaranteed to be in virtual transcript
   *  coordinate space — no second `buildRenderUnits` pass to drift against. */
  onChaptersChange?: ((chapters: Chapter[]) => void) | undefined;
  onViewTailSettled?: (() => void) | undefined;
  viewAnchorIntent?: ViewAnchorIntent | undefined;
  onViewAnchorProbe?: ((probe: ViewAnchorProbe | null) => void) | undefined;
  hasOlderMessages?: boolean | undefined;
  onLoadOlderMessages?: ((restoreBasis?: RestoreBasis) => Promise<void>) | undefined;
  onUpdateOlderMessagesRestore?: ((restoreBasis: RestoreBasis) => void) | undefined;
  loadingOlderMessages?: boolean | undefined;
  olderHistoryError?: string | null | undefined;
  transcriptPositioning: TranscriptPositioningInput;
  onHistoryScrollCommandHandled?: ((completion: TranscriptPositioningCompletion) => void) | undefined;
}

/** Imperative surface exposed to the conversation nav strip. MessageList owns
 *  virtual transcript ref; the nav can't reach it directly because off-screen
 *  rows are unmounted, so a querySelector jump would miss them. */
export interface MessageListHandle {
  /** Scroll the render unit at `unitIndex` (a `historicalUnits` index, which
   *  equals its virtual transcript item index) into view and pulse it once mounted. */
  scrollToUnitIndex: (unitIndex: number) => void;
  scrollToMessageId: (messageId: string) => boolean;
  captureHistoryRestoreBasis: () => RestoreBasis;
}


function formatAttachmentBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function SkillFileChips({
  files,
  activeHighlight = null,
}: {
  files: { original_name: string; size_bytes: number; stored_path?: string }[];
  activeHighlight?: ConversationHighlight | null;
}) {
  if (files.length === 0) return null;
  return (
    <div className="message-files">
      {files.map((file, idx) => (
        <span
          key={`${file.stored_path ?? file.original_name}-${idx}`}
          className="message-file-chip"
          title={file.stored_path}
          data-fragment-id={`message-attachment-${idx}`}
        >
          📎 {activeHighlight?.owner === 'message-attachment' && activeHighlight.fragmentId === `message-attachment-${idx}`
            ? renderHighlightedText(file.original_name, activeHighlight.start, activeHighlight.end)
            : file.original_name}{' '}
          <span className="message-file-size">{formatAttachmentBytes(file.size_bytes)}</span>
        </span>
      ))}
    </div>
  );
}

type OnOpenFile = ((filePath: string, modifiedLines: Set<number>, firstModifiedLine: number) => void) | undefined;

function LiveAgentTurn({ slug, message, ...props }: Omit<React.ComponentProps<typeof AgentMessage>, 'liveBashProgress' | 'message'> & { slug: string | null; message: Message }) {
  const toolUseIds = useMemo(
    () => (Array.isArray(message.content) ? message.content : [])
      .filter((block) => block.type === 'tool_use' && block.name === 'bash')
      .flatMap((block) => block.id ? [block.id] : []),
    [message.content],
  );
  const liveBashProgress = useLiveBashProgressForToolIds(slug, toolUseIds);
  return <AgentMessage message={message} liveBashProgress={liveBashProgress} {...props} />;
}

function LiveToolOnlyAgentTurnGroup({
  slug,
  members,
  ...props
}: Omit<React.ComponentProps<typeof ToolOnlyAgentTurnGroup>, 'liveBashProgress' | 'members'> & {
  slug: string | null;
  members: Extract<HistoricalUnit, { kind: 'tool_only_agent_turn_group' }>['members'];
}) {
  const toolUseIds = useMemo(
    () => members.flatMap((member) => (Array.isArray(member.agent.content) ? member.agent.content : [])
      .filter((block) => block.type === 'tool_use' && block.name === 'bash')
      .flatMap((block) => block.id ? [block.id] : [])),
    [members],
  );
  const liveBashProgress = useLiveBashProgressForToolIds(slug, toolUseIds);
  return <ToolOnlyAgentTurnGroup members={members} liveBashProgress={liveBashProgress} {...props} />;
}

function renderHistoricalUnit(
  unit: HistoricalUnit,
  onOpenFile: OnOpenFile,
  filePathRootDir: string | undefined,
  onRetry: (localId: string) => void,
  onCancelSteering: ((localId: string) => void) | undefined,
  workScopeKey: string | undefined,
  toolActivity: ToolActivity | undefined,
  slug: string | null,
  isLatestAgentMessage: boolean,
  revealRequest: AgentTextRevealRequest | null,
  activeHighlight: ConversationHighlight | null,
  onRevealHandled: ((request: AgentTextRevealRequest) => void) | undefined,
): JSX.Element | null {
  switch (unit.kind) {
    case 'user':
      return <UserMessage message={unit.message} activeHighlight={activeHighlight} />;
    case 'pending_user':
      return (
        <QueuedUserMessage
          message={unit.message}
          onRetry={onRetry}
          onCancelSteering={onCancelSteering}
          activeHighlight={activeHighlight}
        />
      );
    case 'skill': {
      const c = unit.message.content as { name?: string; trigger?: string; args?: string; source?: string; snippet?: string; files?: { original_name: string; size_bytes: number; stored_path?: string }[] };
      const trigger = c.trigger?.trim() || [c.name ? `/${c.name}` : '/skill', c.args?.trim()].filter(Boolean).join(' ');
      return (
        <div id={`message-${unit.message.message_id}`} className={`message ${inputOriginPresentation(unit.message.origin).className}`} data-sequence-id={unit.message.sequence_id}>
          <div className="message-header">
            <span className="message-sender">{inputOriginPresentation(unit.message.origin).label}</span>
            {unit.message.created_at && (
              <span className="message-time" title={new Date(unit.message.created_at).toLocaleString()}>
                {formatMessageTime(unit.message.created_at)}
              </span>
            )}
          </div>
          <div className="message-content">
            <span data-fragment-id="message-text">
              {activeHighlight?.owner === 'message-text'
                ? renderHighlightedText(trigger, activeHighlight.start, activeHighlight.end)
                : <SkillCommandText text={trigger} source={c.source} snippet={c.snippet} />}
            </span>
            <SkillFileChips files={c.files ?? []} activeHighlight={activeHighlight} />
          </div>
        </div>
      );
    }
    case 'agent_turn':
      return (
        <LiveAgentTurn
          slug={slug}
          message={unit.agent}
          toolResults={unit.toolResultsByUseId}
          onOpenFile={onOpenFile}
          filePathRootDir={filePathRootDir}
          workScopeKey={workScopeKey}
          toolActivity={toolActivity}
          isFirstInTurn={unit.isFirstInTurn}
          forceExpandedText={isLatestAgentMessage}
          isLatestAgentMessage={isLatestAgentMessage}
          unitKey={unit.key}
          {...(revealRequest ? { revealRequest } : {})}
          {...(activeHighlight ? { activeHighlight } : {})}
          {...(onRevealHandled ? { onRevealHandled } : {})}
        />
      );
    case 'tool_only_agent_turn_group':
      return (
        <LiveToolOnlyAgentTurnGroup
          slug={slug}
          members={unit.members}
          onOpenFile={onOpenFile}
          filePathRootDir={filePathRootDir}
          workScopeKey={workScopeKey}
          toolActivity={toolActivity}
          isLatestAgentMessage={isLatestAgentMessage}
          unitKey={unit.key}
          {...(revealRequest ? { revealRequest } : {})}
          {...(activeHighlight ? { activeHighlight } : {})}
          {...(onRevealHandled ? { onRevealHandled } : {})}
        />
      );
    case 'continuation': {
      const summary = (unit.message.content as { summary?: string })?.summary;
      const handoff = (unit.message.display_data as ProductHistoricalHandoffDisplayData | null)?.productHistoricalHandoff;
      if (!summary) return null;
      const revealedSummary = activeHighlight?.owner === 'message-text'
        ? renderHighlightedText(summary, activeHighlight.start, activeHighlight.end)
        : undefined;
      return (
        <div id={`message-${unit.message.message_id}`}>
          <CompletedContinuationBoundary
            summary={summary}
            provenance={{ predecessor: unit.message.conversation_id, messageId: unit.message.message_id, ...(handoff ? { successor: handoff.successor_transcript_row_id } : {}) }}
            revealedSummary={revealedSummary}
            revealSummary={revealedSummary !== undefined}
          />
        </div>
      );
    }
    case 'system': {
      const displayData = unit.message.display_data as ProductHistoricalHandoffDisplayData | null;
      if (displayData?.hidden) return null;
      const text = (unit.message.content as { text?: string })?.text;
      if (!text) return null;
      if (displayData?.productHistoricalHandoff) {
        const revealedSummary = activeHighlight?.owner === 'message-text'
          ? renderHighlightedText(text, activeHighlight.start, activeHighlight.end)
          : undefined;
        return (
          <CompletedContinuationBoundary
            summary={text}
            revealedSummary={revealedSummary}
            revealSummary={revealedSummary !== undefined}
          />
        );
      }
      return (
        <div className="system-message">
          <span className="system-message-text" data-fragment-id="message-text">
            {activeHighlight?.owner === 'message-text'
              ? renderHighlightedText(text, activeHighlight.start, activeHighlight.end)
              : text}
          </span>
        </div>
      );
    }
  }
}

function ConnectedSubAgentStatus({ slug, stateData }: { slug: string | undefined; stateData: SubAgentStatusData }) {
  const activity = useSubAgentActivity(slug ?? null);
  return <SubAgentStatus stateData={stateData} activity={activity} />;
}

function renderTailUnit(
  unit: TailUnit,
  slug: string | undefined,
  filePathRootDir: string | undefined,
  onOpenFile: OnOpenFile,
): JSX.Element | null {
  switch (unit.kind) {
    case 'sub_agent_status':
      return <ConnectedSubAgentStatus slug={slug} stateData={unit.state} />;
    case 'streaming_agent':
      if (!slug) return null;
      return (
        <RenderProfiler id="StreamingMessage">
          <StreamingMessage
            slug={slug}
            requestId={unit.key}
            isFirstInTurn={unit.isFirstInTurn}
            rootDir={filePathRootDir}
            onOpenFile={onOpenFile ? (filePath) => onOpenFile(filePath, new Set(), 0) : undefined}
          />
        </RenderProfiler>
      );
  }
}

interface ProductHistoricalHandoffDisplayData {
  hidden?: boolean;
  productHistoricalHandoff?: {
    predecessor_transcript_row_id: string;
    successor_transcript_row_id: string;
    continuation_message_id: string;
    segment_ordinal: number;
  };
}

function renderUnit(
  unit: RenderUnit,
  slug: string | undefined,
  onOpenFile: OnOpenFile,
  filePathRootDir: string | undefined,
  onRetry: (localId: string) => void,
  onCancelSteering: ((localId: string) => void) | undefined,
  workScopeKey: string | undefined,
  toolActivity: ToolActivity | undefined,
  isLatestAgentMessage: boolean,
  revealRequest: AgentTextRevealRequest | null,
  activeHighlight: ConversationHighlight | null,
  onRevealHandled: ((request: AgentTextRevealRequest) => void) | undefined,
): JSX.Element | null {
  if (
    unit.kind === 'sub_agent_status' ||
    unit.kind === 'streaming_agent'
  ) {
    return renderTailUnit(unit, slug, filePathRootDir, onOpenFile);
  }
  return renderHistoricalUnit(
    unit,
    onOpenFile,
    filePathRootDir,
    onRetry,
    onCancelSteering,
    workScopeKey,
    toolActivity,
    slug ?? null,
    isLatestAgentMessage,
    revealRequest,
    activeHighlight,
    onRevealHandled,
  );
}

interface SystemPromptHeaderProps {
  systemPrompt: string | undefined;
  error: boolean;
  loading: boolean;
  expanded: boolean;
  onToggle: () => void;
  contentRef: React.RefObject<HTMLPreElement>;
  activeHighlight: { fragmentId: 'system-prompt-text'; start: number; end: number } | null;
}

const SystemPromptHeader = memo(function SystemPromptHeader({
  systemPrompt,
  error,
  loading,
  expanded,
  onToggle,
  contentRef,
  activeHighlight,
}: SystemPromptHeaderProps) {
  return (
    <div className="virtual-transcript-row">
      <div className={`system-prompt-block${expanded ? ' expanded' : ''}`}>
        <button type="button" className="system-prompt-header" onClick={onToggle} aria-label="System prompt preview" aria-expanded={expanded}>
          <span className="system-prompt-label">System prompt preview</span>
          <span className="system-prompt-toggle">
            {expanded ? <ChevronDown /> : <ChevronRight />}
            {expanded ? ' hide' : ' show'}
          </span>
        </button>
        {loading && <p className="system-prompt-note" role="status">{systemPrompt === undefined ? 'Loading system prompt preview…' : 'Refreshing system prompt preview; showing the last preview.'}</p>}
        {error && (
          <p className="system-prompt-note" role="alert">
            <span>{systemPrompt === undefined ? 'Could not load system prompt preview.' : 'Could not refresh system prompt preview; showing the last preview.'}</span>{' '}
            {expanded ? 'Hide and show to retry.' : 'Show to retry.'}
          </p>
        )}
        {expanded && systemPrompt !== undefined && (
          <>
            <p className="system-prompt-note">This is an inspection-time preview. Live requests may differ after files change or during a sub-agent's final, restricted turn.</p>
            <pre ref={contentRef} className="system-prompt-content" data-fragment-id="system-prompt-text">
              {activeHighlight
                ? renderHighlightedText(systemPrompt, activeHighlight.start, activeHighlight.end)
                : systemPrompt}
            </pre>
          </>
        )}
      </div>
    </div>
  );
});

function EmptyTranscriptState() {
  return (
    <div className="empty-state">
      <div className="empty-state-icon"><MessageSquareIcon /></div>
      <p>Start a conversation</p>
    </div>
  );
}

function OpenFindStreamingBuffer({ slug, onChange }: { slug: string; onChange: (buffer: import('../conversation/atom').StreamingBuffer | null) => void }) {
  const buffer = useStreamingBuffer(slug);
  useEffect(() => onChange(buffer), [buffer, onChange]);
  return null;
}

function MessageListImpl({
  marginSlot,
  sourceCallTarget,
  messages,
  streamingRequestId,
  pendingMessages,
  convState,
  onRetry,
  onCancelSteering,
  onOpenFile,
  systemPrompt,
  systemPromptError = false,
  systemPromptLoading = false,
  onSystemPromptExpand,
  conversationId,
  slug,
  filePathRootDir,
  workScopeKey,
  enableMessageSidepanel = true,
  enableMessageFullscreen = false,
  reactionScopeKey,
  reactionDestination,
  onVisibleRangeChange,
  onChaptersChange,
  onViewTailSettled,
  viewAnchorIntent,
  onViewAnchorProbe,
  hasOlderMessages = false,
  onLoadOlderMessages,
  onUpdateOlderMessagesRestore,
  loadingOlderMessages = false,
  olderHistoryError,
  transcriptPositioning,
  onHistoryScrollCommandHandled,
}: MessageListProps, ref: React.ForwardedRef<MessageListHandle>) {
  const findScopeId = `conversation-transcript:${conversationId ?? 'empty'}`;
  const { activeScope } = useFocusScope();
  const { pushScope, popScope } = useFocusScopeCommands();
  const { density } = useDensity();
  const [findStreamingBuffer, setFindStreamingBuffer] = useState<import('../conversation/atom').StreamingBuffer | null>(null);
  const [systemPromptExpanded, setSystemPromptExpanded] = useState(false);
  const systemPromptRef = useRef<HTMLPreElement | null>(null);
  const [hasUnreadTailContent, setHasUnreadTailContent] = useState(false);
  const firstVisibleUnitIndexRef = useRef(0);
  const continuityRestoreInFlightRef = useRef(false);
  const transcriptRef = useRef<VirtualTranscriptHandle>(null);
  const scrollerRef = useRef<HTMLElement | null>(null);
  const scrollMachineRef = useRef(initialScrollMachineState(conversationId));
  const loadedHistoryBoundaryKeysRef = useRef(new Set<string>());
  const boundaryConversationIdRef = useRef(conversationId);
  const previousFirstMessageIdRef = useRef<string | null>(null);
  const previousFirstHistoricalKeyRef = useRef<string | null>(null);
  if (boundaryConversationIdRef.current !== conversationId) {
    boundaryConversationIdRef.current = conversationId;
    loadedHistoryBoundaryKeysRef.current.clear();
    previousFirstMessageIdRef.current = null;
    previousFirstHistoricalKeyRef.current = null;
  }
  const firstMessageId = messages[0]?.message_id ?? null;
  if (
    previousFirstMessageIdRef.current !== null
    && firstMessageId !== previousFirstMessageIdRef.current
    && messages.some((message) => message.message_id === previousFirstMessageIdRef.current)
    && previousFirstHistoricalKeyRef.current !== null
  ) {
    loadedHistoryBoundaryKeysRef.current.add(previousFirstHistoricalKeyRef.current);
  }
  previousFirstMessageIdRef.current = firstMessageId;

  const streamingHandle = useMemo(
    () => (streamingRequestId !== null ? { key: streamingRequestId } : null),
    [streamingRequestId],
  );

  // Split memos at the transform's natural boundary: historical units must
  // NOT rebuild on conversation state ticks. A rebuild gives every unit a
  // fresh object and toolResultsByUseId Map identity, which defeats
  // AgentMessage's memo() and re-renders every mounted row on every state
  // transition (sending → streaming → tool_executing → …) for zero visual
  // change.
  const { historicalUnits, endsInAgentRun } = useMemo(
    () => buildHistoricalUnits({
      messages,
      pendingMessages,
      groupBoundariesBeforeKeys: loadedHistoryBoundaryKeysRef.current,
    }),
    [messages, pendingMessages],
  );
  previousFirstHistoricalKeyRef.current = historicalUnits[0]?.key ?? null;
  const tailUnits = useMemo(
    () => buildTailUnits({
      convState,
      streamingHandle,
      endsInAgentRun,
      finalizedAgentKeys: new Set(
        historicalUnits.flatMap((unit) => agentTurnsInHistoricalUnit(unit).map((member) => member.key)),
      ),
    }),
    [convState, streamingHandle, endsInAgentRun, historicalUnits],
  );

  const allUnits = useMemo<RenderUnit[]>(
    () => [...historicalUnits, ...tailUnits],
    [historicalUnits, tailUnits],
  );

  const latestAgentKey = useMemo(() => {
    for (let i = historicalUnits.length - 1; i >= 0; i -= 1) {
      const unit = historicalUnits[i];
      if (!unit) continue;
      const members = agentTurnsInHistoricalUnit(unit);
      if (members.length > 0) return members[members.length - 1]!.key;
    }
    return null;
  }, [historicalUnits]);

  const findSurfaceKey = useMemo(
    () => createSurfaceKey(`conversation-transcript:${conversationId ?? 'empty'}`),
    [conversationId],
  );
  const [pendingRevealRequest, setPendingRevealRequest] = useState<AgentTextRevealRequest | null>(null);
  const sourceMessageId = sourceCallTarget?.messageId ?? null;
  const requestedSourceToolId = sourceCallTarget?.toolUseId ?? null;
  const sourceToolId = useMemo(() => {
    if (!sourceMessageId || !requestedSourceToolId) return null;
    const owner = historicalUnits.flatMap(agentTurnsInHistoricalUnit).find(turn => turn.agent.message_id === sourceMessageId)?.agent;
    return Array.isArray(owner?.content) && owner.content.some(block => block.type === 'tool_use' && block.id === requestedSourceToolId && block.name !== 'think')
      ? requestedSourceToolId : null;
  }, [historicalUnits, requestedSourceToolId, sourceMessageId]);
  const sourceRevealRequest = useMemo<AgentTextRevealRequest | null>(() => {
    const sourceUnit = sourceMessageId ? findHistoricalUnitLocationByMessageId(historicalUnits, sourceMessageId) : null;
    return sourceUnit && sourceToolId ? {
      unitKey: historicalUnits[sourceUnit.unitIndex]!.key, fragmentId: 'tool-use-input',
      revealTarget: { kind: 'tool-use-input', toolUseId: sourceToolId, fragmentId: 'tool-use-input' }, nonce: 0,
    } : null;
  }, [historicalUnits, sourceMessageId, sourceToolId]);

  const [findRevealVersion, setFindRevealVersion] = useState(0);
  const handleFindCommands = useCallback((commands: readonly FindSessionCommand<ConversationSearchMatchTarget, HTMLElement | null>[]) => {
    commands.forEach((command) => {
      switch (command.kind) {
        case 'focus-query':
          break;
        case 'restore-focus':
          requestAnimationFrame(() => {
            const focusTarget = command.focusOrigin?.isConnected
              ? command.focusOrigin
              : scrollerRef.current;
            focusTarget?.focus();
          });
          break;
        case 'reveal-match':
          setFindRevealVersion((version) => version + 1);
          break;
        case 'clear-decorations':
          scrollerRef.current?.querySelectorAll('.viewer-find-row-match, .viewer-find-row-match--active')
            .forEach((element) => element.classList.remove('viewer-find-row-match', 'viewer-find-row-match--active'));
          setPendingRevealRequest(null);
          break;
      }
    });
  }, []);
  const { state: findState, send: sendFind } = useFindSession<ConversationSearchMatchTarget, HTMLElement | null>({
    onCommands: handleFindCommands,
  });
  const findSession = findState.status === 'open' ? findState : null;
  const findOpen = findSession !== null;
  const findQuery = findSession?.query ?? '';
  const findUsesLiveBashProgress = findOpen && findQuery.length > 0;
  const findLiveBashProgress = useLiveBashProgressForToolIds(
    findUsesLiveBashProgress ? slug ?? null : null,
    findUsesLiveBashProgress ? null : EMPTY_TOOL_IDS,
  );
  const findProjection = useMemo(
    () => (findOpen && findQuery.length > 0
      ? buildConversationSearchProjection(allUnits, findQuery, {
          density,
          latestAgentKey,
          streamingBuffer: findStreamingBuffer,
          systemPrompt: systemPrompt ?? null,
          systemPromptExpanded,
          liveBashProgress: findLiveBashProgress,
        })
      : { sources: [], matches: [] }),
    [allUnits, density, findLiveBashProgress, findOpen, findQuery, findStreamingBuffer, latestAgentKey, systemPrompt, systemPromptExpanded]
  );
  const findSessionMatches = useMemo(
    () => conversationProjectionSessionMatches(findProjection, allUnits),
    [findProjection, allUnits],
  );
  const activeFindIndex = findSession ? activeSessionMatchIndex(findSession.matches, findSession.activeMatchId) : -1;
  const activeFindMatchId = findSession?.activeMatchId ?? null;
  const activeFindMatch = activeFindIndex >= 0 ? findSession?.matches[activeFindIndex]?.target ?? null : null;
  const activeFindMatchRef = useRef(activeFindMatch);
  activeFindMatchRef.current = activeFindMatch;
  const findSourcesRef = useRef(findProjection.sources);
  findSourcesRef.current = findProjection.sources;
  const handledFindRevealVersion = useRef(0);
  const activeFindRevealTarget = activeFindMatch?.kind === 'unit-text'
    ? findSourcesRef.current.find((candidate) => candidate.id === activeFindMatch.sourceId)?.revealTarget ?? null
    : null;
  const activeFindHighlight = useMemo((): (ConversationHighlight & { unitKey: string }) | null => {
    if (activeFindMatch?.kind !== 'unit-text' || !activeFindMatch.fragmentId || !activeFindRevealTarget) return null;
    const range = {
      unitKey: activeFindMatch.unitKey,
      fragmentId: activeFindMatch.fragmentId,
      start: activeFindMatch.start,
      end: activeFindMatch.end,
    };
    return activeFindRevealTarget.kind === 'message-attachment'
      ? { ...range, owner: 'message-attachment' }
      : activeFindRevealTarget.kind === 'message-text'
        ? { ...range, owner: 'message-text' }
      : activeFindRevealTarget.kind === 'agent-text'
        ? { ...range, owner: 'agent-text' }
      : activeFindRevealTarget.kind === 'tool-use-input'
        ? { ...range, owner: 'tool-input', toolUseId: activeFindRevealTarget.toolUseId }
        : 'toolUseId' in activeFindRevealTarget
          ? { ...range, owner: 'tool-result', toolUseId: activeFindRevealTarget.toolUseId }
          : null;
  }, [activeFindMatch, activeFindRevealTarget]);
  const activeSystemPromptHighlight = activeFindMatch?.kind === 'header-text'
    ? {
        fragmentId: activeFindMatch.fragmentId,
        start: activeFindMatch.start,
        end: activeFindMatch.end,
      }
    : null;
  const findRowByKey = useCallback((key: string): Element | null => {
    const scroller = scrollerRef.current;
    if (!scroller) return null;
    try {
      return scroller.querySelector(`[data-render-unit-key="${CSS.escape(key)}"]`);
    } catch {
      return null;
    }
  }, []);
  const handleRevealHandled = useCallback((request: AgentTextRevealRequest) => {
    setPendingRevealRequest((current) => (current?.nonce === request.nonce ? null : current));
  }, []);
  const openFind = useCallback(() => {
    const focusOrigin = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    sendFind({
      type: 'open',
      surface: { key: findSurfaceKey, query: '', matches: [], focusOrigin },
    });
  }, [findSurfaceKey, sendFind]);
  const closeFind = useCallback(() => sendFind({ type: 'close' }), [sendFind]);

  useEffect(() => {
    if (!findOpen) return undefined;
    pushScope(findScopeId);
    return () => popScope(findScopeId);
  }, [findOpen, findScopeId, popScope, pushScope]);
  useViewerFindKeyboardShortcut({
    scopeId: findScopeId,
    onOpen: openFind,
    allowWhenNoActiveScope: true,
  });
  useEffect(() => {
    if (!findOpen) return undefined;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (activeScope !== findScopeId) return;
      const target = event.target as HTMLElement | null;
      const isBodyFindInput = target instanceof HTMLElement && target.dataset['viewerFindInput'] === 'true';
      if (isBodyFindInput) return;
      event.preventDefault();
      event.stopPropagation();
      closeFind();
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [activeScope, closeFind, findOpen, findScopeId]);
  const findConversationRef = useRef(conversationId);
  useEffect(() => {
    if (findConversationRef.current === conversationId) return;
    findConversationRef.current = conversationId;
    sendFind({ type: 'reset' });
  }, [conversationId, sendFind]);
  useEffect(() => {
    if (!findOpen || findQuery.length === 0) return;
    sendFind({ type: 'refresh-results', matches: findSessionMatches });
  }, [findOpen, findQuery, findSessionMatches, sendFind]);
  const changeFindQuery = useCallback((query: string) => sendFind({ type: 'set-query', query }), [sendFind]);
  const nextFindMatch = useCallback(() => sendFind({ type: 'next' }), [sendFind]);
  const previousFindMatch = useCallback(() => sendFind({ type: 'previous' }), [sendFind]);

  // Chapters are derived here, not in a parent, so they share the exact
  // `historicalUnits` array the virtual transcript renders — a chapter's
  // `unitIndex` is therefore a valid `scrollToIndex` target with no second build to drift
  // against. Reported up via callback for the nav strip above the list.
  const resolutions = useMemo(() => collectQuestionResolutions(messages), [messages]);
  const pendingAskMessageId = convState.type === 'awaiting_user_response'
    ? convState.ask_message_id ?? null
    : null;
  const chapters = useMemo(
    () => buildConversationChapters(historicalUnits, { resolutions, pendingAskMessageId }),
    [historicalUnits, resolutions, pendingAskMessageId],
  );
  const onChaptersChangeRef = useRef(onChaptersChange);
  onChaptersChangeRef.current = onChaptersChange;
  useEffect(() => {
    onChaptersChangeRef.current?.(chapters);
  }, [chapters]);

  const isEmpty = allUnits.length === 0;
  const toolActivity = useMemo(() => getToolActivity(convState), [convState]);

  const detachGestureListenersRef = useRef<(() => void) | null>(null);
  const retainedStopRef = useRef<(receipt: OwnedTouchStop) => void>(() => {});
  const ownedTouchTargetsRef = useRef<OwnedTouchTargets | null>(null);
  if (!ownedTouchTargetsRef.current) {
    ownedTouchTargetsRef.current = new OwnedTouchTargets(receipt => retainedStopRef.current(receipt));
  }
  const committedTouchOwnerRef = useRef(conversationId);
  const touchRefRevisionRef = useRef(0);
  const seenTouchStopsRef = useRef(new WeakSet<TouchEvent>());
  useLayoutEffect(() => {
    const controller = ownedTouchTargetsRef.current!;
    committedTouchOwnerRef.current = conversationId;
    if (scrollerRef.current) controller.bind(scrollerRef.current, committedTouchOwnerRef.current);
    return () => controller.clear();
  }, [conversationId]);
  const settleSnapRafRef = useRef(0);
  const tailFollowRafRef = useRef(0);
  const settleWatchTimerRef = useRef(0);
  const dispatchScrollEventRef = useRef<(event: ScrollEvent) => void>(() => {});
  const transcriptPositioningStateRef = useRef(initialTranscriptPositioningState(
    transcriptPositioning.kind === 'idle' ? transcriptPositioning.view : transcriptPositioning.command.view,
  ));
  const authoritativePositioningKey = transcriptPositioning.kind === 'positioning'
    && transcriptPositioning.command.view.conversationId === conversationId
    ? transcriptPositioningCommandKey(transcriptPositioning.command)
    : null;
  const dispatchTranscriptPositioningRef = useRef<(event: TranscriptPositioningEvent) => void>(() => {});
  const lastPhysicalSnapshotRef = useRef<VirtualTranscriptPhysicalSnapshot | null>(null);
  const viewAnchorIntentRef = useRef(viewAnchorIntent);
  viewAnchorIntentRef.current = viewAnchorIntent;
  const viewAnchorTerminalRef = useRef<ViewAnchorTerminal | null>(null);
  const viewAnchorCommandOwnerRef = useRef<{ key: string; scope: string } | null>(null);
  useLayoutEffect(() => {
    onViewAnchorProbe?.(() => {
      const intent = viewAnchorIntentRef.current;
      return intent ? observeOwningAnchor(intent, viewAnchorTerminalRef.current, transcriptPositioningStateRef.current, scrollMachineRef.current, scrollerRef.current) : { kind: 'pending' };
    });
    return () => onViewAnchorProbe?.(null);
  }, [onViewAnchorProbe]);
  const transcriptPositioningViewKeyRef = useRef(historyViewKey(
    transcriptPositioning.kind === 'idle' ? transcriptPositioning.view : transcriptPositioning.command.view,
  ));
  const currentHistoryViewKey = historyViewKey(
    transcriptPositioning.kind === 'idle' ? transcriptPositioning.view : transcriptPositioning.command.view,
  );
  const currentHistoryViewKeyRef = useRef(currentHistoryViewKey);
  currentHistoryViewKeyRef.current = currentHistoryViewKey;
  const executorAttachEpochRef = useRef(0);
  const cancelPendingExecutorDetachRef = useRef<(() => void) | null>(null);
  const earlierHistoryRequestScheduledRef = useRef(false);
  const cancelScheduledEarlierHistoryRef = useRef<(() => void) | null>(null);
  const requestEarlierHistoryRef = useRef<(source: 'range' | 'upward-intent' | 'retry') => void>(() => {});
  const updateEarlierHistoryRestoreRef = useRef<() => void>(() => {});
  /** Where each owned finger went down, keyed by identifier. Per-touch
   *  because any one of them dragging is upward intent, and a single baseline
   *  can only ever describe one of them. */
  const touchStartYRef = useRef(new Map<number, number>());
  /** Identifiers of touches that began on the transcript. Counts are taken
   *  by intersecting this with the event's live `touches` list: the set alone
   *  over-counts a finger whose row was unmounted mid-gesture (its touchend
   *  reaches no listener at all), while `touches` alone counts fingers down
   *  elsewhere on the page. The intersection is both scoped and self-healing,
   *  since a vanished touch is absent from every later event's list. */
  const scrollerTouchIdsRef = useRef(new Set<number>());
  const lastTouchAtMs = useRef(0);
  const abandonStaleGestureRef = useRef<() => void>(() => {});
  const staleGestureTimerRef = useRef(0);

  const readScrollSnapshot = useCallback((): ScrollSnapshot | null => {
    const s = scrollerRef.current;
    return s ? snapshotOf(s) : null;
  }, []);

  // Physical tail edge, forwarded verbatim (scroll_policy.allium).
  const handlePinnedStateChange = useCallback((pinned: boolean) => {
    dispatchScrollEventRef.current({ type: 'viewportPinnedChanged', atBottom: pinned });
  }, []);

  const scheduleDomBottomWrite = useCallback(() => {
    if (settleSnapRafRef.current !== 0) return;
    settleSnapRafRef.current = requestAnimationFrame(() => {
      settleSnapRafRef.current = 0;
      dispatchScrollEventRef.current({ type: 'settleProbe', snapshot: readScrollSnapshot(), nowMs: Date.now() });
    });
  }, [readScrollSnapshot]);

  const scheduleTailFollow = useCallback((conversationIdAtSchedule: string | undefined) => {
    if (tailFollowRafRef.current !== 0) {
      cancelAnimationFrame(tailFollowRafRef.current);
    }
    tailFollowRafRef.current = requestAnimationFrame(() => {
      tailFollowRafRef.current = 0;
      const machine = scrollMachineRef.current;
      const authorized =
        machine.kind === 'live' &&
        machine.conversationId === conversationIdAtSchedule &&
        machine.follow.kind !== 'reading' &&
        machine.follow.kind !== 'navigating' &&
        !(machine.gesture.kind === 'touch' && machine.gesture.moved);
      if (authorized) {
        transcriptRef.current?.scrollToTail();
      }
    });
  }, []);

  const stopSettleWatch = useCallback(() => {
    if (settleSnapRafRef.current !== 0) {
      cancelAnimationFrame(settleSnapRafRef.current);
      settleSnapRafRef.current = 0;
    }
    if (tailFollowRafRef.current !== 0) {
      cancelAnimationFrame(tailFollowRafRef.current);
      tailFollowRafRef.current = 0;
    }
    if (settleWatchTimerRef.current !== 0) {
      clearInterval(settleWatchTimerRef.current);
      settleWatchTimerRef.current = 0;
    }
  }, []);

  const startSettleWatch = useCallback(() => {
    scheduleDomBottomWrite();
    if (settleWatchTimerRef.current !== 0) return;
    settleWatchTimerRef.current = window.setInterval(() => {
      dispatchScrollEventRef.current({ type: 'settleProbe', snapshot: readScrollSnapshot(), nowMs: Date.now() });
    }, SETTLE_WATCH_INTERVAL_MS);
  }, [readScrollSnapshot, scheduleDomBottomWrite]);

  const applyScrollEffects = useCallback((effects: ScrollEffect[]) => {
    for (const effect of effects) {
      switch (effect.type) {
        case 'snapToLastIndex':
          transcriptRef.current?.scrollToTail();
          break;
        case 'scheduleTailFollow':
          scheduleTailFollow(effect.conversationId);
          break;
        case 'scheduleDomBottomWrite':
          scheduleDomBottomWrite();
          break;
        case 'writeDomBottom': {
          const s = scrollerRef.current;
          if (s) s.scrollTop = s.scrollHeight;
          break;
        }
        case 'startSettleWatch':
          startSettleWatch();
          break;
        case 'stopSettleWatch':
          stopSettleWatch();
          break;
        case 'showUnread':
          setHasUnreadTailContent(true);
          break;
        case 'clearUnread':
          setHasUnreadTailContent(false);
          break;
      }
    }
  }, [scheduleDomBottomWrite, scheduleTailFollow, startSettleWatch, stopSettleWatch]);

  const viewTailSettledRef = useRef(onViewTailSettled);
  viewTailSettledRef.current = onViewTailSettled;
  const dispatchScrollEvent = useCallback((event: ScrollEvent) => {
    const next = reduceScrollMachine(scrollMachineRef.current, event);
    scrollMachineRef.current = next.state;
    // REQ-VT-008: intent follows every reduction.

    transcriptRef.current?.setTailFollowAllowed(tailFollowGranted(next.state));
    applyScrollEffects(next.effects);
    if (next.state.kind === 'live' && next.state.follow.kind === 'following' && next.state.geometry.atBottom && next.state.gesture.kind === 'idle') {
      viewTailSettledRef.current?.();
    }
  }, [applyScrollEffects]);
  dispatchScrollEventRef.current = dispatchScrollEvent;

  useEffect(() => {
    return stopSettleWatch;
  }, [stopSettleWatch]);

  const handleScrollerRef = useCallback((ref: HTMLElement | Window | null) => {
    detachGestureListenersRef.current?.();
    detachGestureListenersRef.current = null;
    scrollerRef.current = ref instanceof HTMLElement ? ref : null;
    const refRevision = ++touchRefRevisionRef.current;
    if (!(ref instanceof HTMLElement)) {
      retainedStopRef.current = () => {};
      queueMicrotask(() => {
        if (touchRefRevisionRef.current === refRevision && !scrollerRef.current) {
          ownedTouchTargetsRef.current!.clear();
        }
      });
    }
    if (ref instanceof HTMLElement) {
      ownedTouchTargetsRef.current!.bind(ref, committedTouchOwnerRef.current);
      ref.id = 'messages';
      ref.dataset['appScrollOwner'] = '';
      dispatchScrollEvent({
        type: 'scrollerAttached',
        snapshot: snapshotOf(ref),
      });
      const onPointerDown = () => {
        dispatchTranscriptPositioningRef.current({ type: 'user_interrupted' });
        dispatchScrollEvent({ type: 'interactionStarted' });
      };
      // Reads the last published range instead of taking a synchronized
      // physical snapshot: this runs on every upward scroll and touchmove
      // event, and a snapshot forces a full layout rebuild each call.
      const requestFromUpwardIntent = () => {
        if (firstVisibleUnitIndexRef.current <= 2) requestEarlierHistoryRef.current('upward-intent');
      };
      // scroll_policy.allium AbandonedGestureDiscardsEvidenceWithoutConfirming.
      // Either nothing this scroller owns is still down, or what it owns has
      // gone longer than the bound without an event of its own. An empty set
      // was previously a reason to skip, which is backwards: it is the
      // strongest evidence there is that no observable finger is driving.
      const endUnobservedGesture = () => {
        window.clearTimeout(staleGestureTimerRef.current);
        staleGestureTimerRef.current = 0;
        scrollerTouchIdsRef.current.clear();
        touchStartYRef.current.clear();
        dispatchScrollEvent({ type: 'gestureAbandoned' });
      };
      const abandonStaleGesture = abandonStaleGestureRef.current = () => {
        if (scrollerTouchIdsRef.current.size > 0
          && Date.now() - lastTouchAtMs.current <= GESTURE_STALE_MS) return;
        endUnobservedGesture();
      };
      // The bound has to expire on its own. Checking it only when some later
      // input arrives means a reader who simply stops touching the screen
      // leaves the gesture standing, and streamed content goes on raising
      // unread against an interaction that ended.
      const armStaleGestureTimer = () => {
        window.clearTimeout(staleGestureTimerRef.current);
        if (scrollerTouchIdsRef.current.size === 0) {
          staleGestureTimerRef.current = 0;
          return;
        }
        staleGestureTimerRef.current = window.setTimeout(() => {
          staleGestureTimerRef.current = 0;
          abandonStaleGesture();
        }, GESTURE_STALE_MS + 1);
      };
      // The event's touch list is global — a finger anywhere on the page can
      // appear in it — so every read filters to this scroller's own.
      const ownedTouches = (e: TouchEvent): Touch[] =>
        Array.from(e.touches).filter((t) => scrollerTouchIdsRef.current.has(t.identifier));
      const onTouchStart = (e: TouchEvent) => {
        ownedTouchTargetsRef.current!.start(e);
        const live = new Set(Array.from(e.touches).map((touch) => touch.identifier));
        for (const id of Array.from(scrollerTouchIdsRef.current)) {
          if (!live.has(id)) scrollerTouchIdsRef.current.delete(id);
        }
        // A touch that is already down cannot start again, so a touchstart
        // naming an identifier this scroller still owns is proof the platform
        // recycled it — the touch it belonged to ended without being seen.
        // That is definite, where the staleness bound is only a guess, and it
        // is checked before the timestamp is refreshed so the refresh cannot
        // make the interaction it replaces look current.
        const recycled = Array.from(e.changedTouches)
          .some((touch) => scrollerTouchIdsRef.current.has(touch.identifier));
        // Abandonment discards a gesture's evidence, not the record of which
        // fingers are physically down. An identifier this scroller owns that
        // the browser still reports as down, and that is not the one starting
        // now, belongs to a finger that never lifted — it is a member of
        // whatever gesture follows, and disowning it would let that gesture
        // resolve at zero remaining touches while it is still dragging.
        const starting = new Set(Array.from(e.changedTouches).map((touch) => touch.identifier));
        const survivors = Array.from(scrollerTouchIdsRef.current)
          .filter((id) => live.has(id) && !starting.has(id));
        // A new touch must not inherit the evidence of a gesture that already
        // ended, and that gesture cannot be resolved either: the position it
        // ended at was never observed, and the current one belongs to a later
        // moment.
        if (recycled) endUnobservedGesture();
        else abandonStaleGesture();
        lastTouchAtMs.current = Date.now();
        for (const id of survivors) {
          scrollerTouchIdsRef.current.add(id);
        }
        for (const touch of Array.from(e.changedTouches)) {
          scrollerTouchIdsRef.current.add(touch.identifier);
        }
        for (const touch of ownedTouches(e)) {
          if (!touchStartYRef.current.has(touch.identifier)) {
            touchStartYRef.current.set(touch.identifier, touch.clientY);
          }
        }
        armStaleGestureTimer();
        dispatchTranscriptPositioningRef.current({ type: 'user_interrupted' });
        dispatchScrollEvent({ type: 'touchStarted' });
      };
      const onTouchMove = (e: TouchEvent) => {
        lastTouchAtMs.current = Date.now();
        armStaleGestureTimer();
        dispatchScrollEvent({ type: 'touchMoved' });
        // Any owned finger dragging down reveals earlier content, so ask each
        // against its own starting point rather than picking one to speak for
        // the rest.
        const draggedDown = ownedTouches(e).some((touch) => {
          const start = touchStartYRef.current.get(touch.identifier);
          return start !== undefined && touch.clientY > start;
        });
        if (draggedDown) {
          requestFromUpwardIntent();
        }
      };
      const resolveTouchStop = (e: TouchEvent, type: 'touchEnded' | 'touchCancelled', receipt?: OwnedTouchStop) => {
        const identifiers = receipt?.identifiers ?? Array.from(e.changedTouches).map(touch => touch.identifier);
        const admitted = receipt !== undefined || identifiers.some(id => scrollerTouchIdsRef.current.has(id));
        if (admitted && seenTouchStopsRef.current.has(e)) return;
        if (admitted) seenTouchStopsRef.current.add(e);
        lastTouchAtMs.current = Date.now();
        let owned = receipt !== undefined;
        for (const id of identifiers) {
          if (scrollerTouchIdsRef.current.delete(id)) owned = true;
        }
        // Prune anything the browser no longer reports as down, so a touch
        // whose row was unmounted before it lifted cannot hold the gesture
        // open past this event.
        const live = new Set(Array.from(e.touches).map((touch) => touch.identifier));
        for (const id of Array.from(scrollerTouchIdsRef.current)) {
          if (!live.has(id)) scrollerTouchIdsRef.current.delete(id);
        }
        if (!owned) {
          // A touch anywhere on the page reaches this listener, and the
          // pruning above can take away the last transcript touch whose own
          // end was never delivered. Nothing later would notice.
          abandonStaleGesture();
          return;
        }
        // Only the fingers that actually left lose their baselines; the ones
        // still down keep measuring against where they started.
        for (const id of Array.from(touchStartYRef.current.keys())) {
          if (!scrollerTouchIdsRef.current.has(id)) touchStartYRef.current.delete(id);
        }
        armStaleGestureTimer();
        dispatchScrollEvent({
          type,
          remainingTouches: receipt?.remainingIdentifiers.length ?? scrollerTouchIdsRef.current.size,
          snapshot: snapshotOf(ref),
        });
      };
      retainedStopRef.current = receipt => resolveTouchStop(receipt.event, receipt.type, receipt);
      const onTouchEnd = (e: TouchEvent) => {
        if (!ownedTouchTargetsRef.current!.stop(e)) resolveTouchStop(e, 'touchEnded');
      };
      const onTouchCancel = (e: TouchEvent) => {
        if (!ownedTouchTargetsRef.current!.stop(e)) resolveTouchStop(e, 'touchCancelled');
      };
      const onWheel = (e: WheelEvent) => {
        abandonStaleGesture();
        dispatchTranscriptPositioningRef.current({ type: 'user_interrupted' });
        dispatchScrollEvent({ type: 'interactionStarted' });
        if (e.deltaY < 0) {
          dispatchScrollEvent({ type: 'upwardIntent' });
          requestFromUpwardIntent();
        }
      };
      const onScroll = () => {
        if (continuityRestoreInFlightRef.current) {
          const active = transcriptPositioningStateRef.current.active;
          const phase = transcriptPositioningStateRef.current.phase;
          if (active?.command.kind === 'restore_after_prefix_expansion' && phase?.kind === 'awaiting_physical') {
            const snapshot = transcriptRef.current?.physicalSnapshot(phase.targetIndex) ?? null;
            const actualOffset = snapshot?.targetOffset ?? null;
            if (actualOffset !== null && Math.abs(actualOffset - active.command.viewportStartOffset) > RESTORE_OFFSET_TOLERANCE_PX) {
              dispatchTranscriptPositioningRef.current({ type: 'user_interrupted' });
            }
          }
          return;
        }
        // Echoes of VirtualTranscript's own writes (anchor compensation,
        // drift reconcile, tail snap) carry no user intent: update geometry
        // without direction classification, which would otherwise mistake a
        // compensation write inside the pin zone for a user tail return.
        if (transcriptRef.current?.isProgrammaticScroll(ref.scrollTop)) {
          dispatchScrollEvent({
            type: 'scrollerAttached',
            snapshot: snapshotOf(ref),
          });
          updateEarlierHistoryRestoreRef.current();
          return;
        }
        const snapshot = snapshotOf(ref);
        const clampedTop = snapshot.scrollTop;
        // The recorded position is already in range, but the range itself
        // moves as content grows and shrinks, so re-clamp it against the one
        // in force now before comparing two positions across that change.
        const machine = scrollMachineRef.current;
        const previousTop = machine.kind === 'live' || machine.kind === 'mount-rescue'
          ? clampScrollTop(machine.geometry.lastSnapshot?.scrollTop ?? clampedTop, ref)
          : clampedTop;
        // Three outcomes, not two. Clamping collapses rubber-band frames onto
        // the position already held, and a standstill is not movement in
        // either direction: folding it into downward would let the bounce at
        // an edge confirm a tail return the reader never travelled to.
        if (clampedTop === previousTop) {
          dispatchScrollEvent({ type: 'scrollerAttached', snapshot });
        } else if (clampedTop < previousTop) {
          dispatchScrollEvent({ type: 'upwardIntent', snapshot });
          requestFromUpwardIntent();
        } else {
          dispatchScrollEvent({ type: 'downwardMovement', snapshot });
        }
        updateEarlierHistoryRestoreRef.current();
      };
      const UPWARD_KEYS = new Set(['ArrowUp', 'PageUp', 'Home']);
      const DOWNWARD_KEYS = new Set(['ArrowDown', 'PageDown', 'End', ' ']);
      const onKeyDown = (e: KeyboardEvent) => {
        // The chat route locks its ancestors' overflow, so this scroller is the
        // only scrollable box and it is a descendant of the body — a key
        // arriving with the body as target scrolls nothing at all. Treating
        // one as viewport movement cancels a positioning command and hands
        // over ownership for a scroll that never happened.
        const target = e.target;
        if (!(target instanceof Node) || !ref.contains(target)) return;
        // A key only takes the viewport over when its default action is to
        // move it. Typing consumes these keys outright, and Space activates a
        // focused control rather than paging the transcript — treating either
        // as a takeover would tell the policy a reader moved a viewport that
        // never moved.
        if (target instanceof HTMLElement && isTextEntry(target)) return;
        if (e.key === ' ' && target instanceof HTMLElement && consumesSpace(target)) return;
        // Shift+Space is the browser's page-up, so the same key means
        // opposite directions depending on the modifier.
        // Shift+Space is the browser's page-up, so the same key means
        // opposite directions depending on the modifier.
        const upward = UPWARD_KEYS.has(e.key) || (e.key === ' ' && e.shiftKey);
        // Keys that drive the transcript toward the tail take the viewport
        // over just as upward ones do. Recognising only upward keys left a
        // jump stuck in its positioning phase, which then refused to confirm
        // the arrival the reader had keyed their way to.
        if (!upward && !DOWNWARD_KEYS.has(e.key)) return;
        abandonStaleGesture();
        dispatchTranscriptPositioningRef.current({ type: 'user_interrupted' });
        dispatchScrollEvent({ type: 'interactionStarted' });
        if (!upward) return;
        dispatchScrollEvent({ type: 'upwardIntent' });
        requestFromUpwardIntent();
      };
      ref.addEventListener('pointerdown', onPointerDown, { passive: true });
      ref.addEventListener('touchstart', onTouchStart, { passive: true });
      ref.addEventListener('touchmove', onTouchMove, { passive: true });
      ref.addEventListener('touchend', onTouchEnd, { passive: true });
      ref.addEventListener('touchcancel', onTouchCancel, { passive: true });
      window.addEventListener('touchend', onTouchEnd, { passive: true });
      window.addEventListener('touchcancel', onTouchCancel, { passive: true });
      ref.addEventListener('wheel', onWheel, { passive: true });
      ref.addEventListener('scroll', onScroll, { passive: true });
      window.addEventListener('keydown', onKeyDown);
      detachGestureListenersRef.current = () => {
        window.clearTimeout(staleGestureTimerRef.current);
        staleGestureTimerRef.current = 0;
        ref.removeEventListener('pointerdown', onPointerDown);
        ref.removeEventListener('touchstart', onTouchStart);
        ref.removeEventListener('touchmove', onTouchMove);
        ref.removeEventListener('touchend', onTouchEnd);
        ref.removeEventListener('touchcancel', onTouchCancel);
        window.removeEventListener('touchend', onTouchEnd);
        window.removeEventListener('touchcancel', onTouchCancel);
        scrollerTouchIdsRef.current.clear();
        ref.removeEventListener('wheel', onWheel);
        ref.removeEventListener('scroll', onScroll);
        window.removeEventListener('keydown', onKeyDown);
      };
    }
  }, [dispatchScrollEvent]);

  // Read latest length without re-binding the callback per render.
  // `data.length === 0` is reachable when systemPrompt is present but no
  // messages have arrived; calling `scrollToIndex({ index: 'LAST' })` on
  // an empty list is library-undefined.
  const allUnitsLengthRef = useRef(allUnits.length);
  allUnitsLengthRef.current = allUnits.length;

  const prevMessagesLengthRef = useRef(messages.length);
  const prevStreamingRequestIdRef = useRef(streamingRequestId);
  const prevPendingLengthRef = useRef(pendingMessages.length);
  const prevConversationIdRef = useRef(conversationId);
  const streamingRequestIdRef = useRef(streamingRequestId);
  const convStateRef = useRef(convState);
  streamingRequestIdRef.current = streamingRequestId;
  convStateRef.current = convState;

  useEffect(() => {
    const conversationChanged = prevConversationIdRef.current !== conversationId;
    const messagesGrew = messages.length > prevMessagesLengthRef.current;
    const streamingStarted =
      prevStreamingRequestIdRef.current === null && streamingRequestId !== null;
    const pendingGrew = pendingMessages.length > prevPendingLengthRef.current;

    prevConversationIdRef.current = conversationId;
    prevMessagesLengthRef.current = messages.length;
    prevStreamingRequestIdRef.current = streamingRequestId;
    prevPendingLengthRef.current = pendingMessages.length;

    if (conversationChanged) {
      lastPhysicalSnapshotRef.current = null;
      dispatchScrollEvent({ type: 'conversationChanged', conversationId });
      return;
    }
    if (messagesGrew || streamingStarted || pendingGrew) {
      dispatchScrollEvent({ type: 'tailContentAdvanced' });
    }
  }, [conversationId, dispatchScrollEvent, messages.length, pendingMessages.length, streamingRequestId]);

  const handleTotalListHeightChanged = useCallback((newHeight: number) => {
    const tailActivity: TailActivity =
      streamingRequestIdRef.current !== null || convStateRef.current.type === 'awaiting_sub_agents'
        ? 'active'
        : 'none';
    const machine = scrollMachineRef.current;
    const measurement = {
      totalHeight: newHeight,
      unitCount: allUnitsLengthRef.current,
      snapshot: readScrollSnapshot(),
    };
    dispatchScrollEvent(
      (machine.kind === 'unmeasured' || machine.kind === 'measured-empty') ||
      machine.conversationId !== conversationId
      ? {
          type: 'conversationMeasured',
          conversationId,
          ...measurement,
          nowMs: Date.now(),
        }
      : {
          type: 'heightChanged',
          ...measurement,
          tailActivity,
        });
  }, [conversationId, dispatchScrollEvent, readScrollSnapshot]);

  const scrollToNewest = useCallback(() => {
    abandonStaleGestureRef.current();
    dispatchScrollEvent({ type: 'jumpToNewestRequested', unitCount: allUnitsLengthRef.current });
  }, [dispatchScrollEvent]);

  // A navigation jump has one positioning owner: VirtualTranscript. The selected
  // key remains pending until its virtualized row mounts, at which point the row
  // ref applies presentation-only highlighting without moving the scroller.
  const pendingPulseRef = useRef<{
    conversationId: string | undefined;
    key: string;
    memberMessageId?: string;
    toolUseId?: string;
  } | null>(null);
  const highlightedTargetRef = useRef<Element | null>(null);
  const pulseTimerRef = useRef(0);

  const clearHighlight = useCallback(() => {
    if (pulseTimerRef.current !== 0) {
      clearTimeout(pulseTimerRef.current);
      pulseTimerRef.current = 0;
    }
    highlightedTargetRef.current?.classList.remove('jump-highlight');
    highlightedTargetRef.current = null;
  }, []);

  const pulseMountedRow = useCallback((key: string, row: HTMLDivElement | null) => {
    const pending = pendingPulseRef.current;
    if (
      row === null ||
      pending === null ||
      pending.conversationId !== conversationId ||
      pending.key !== key
    ) return;
    const toolTarget = pending.toolUseId ? row.querySelector(`[data-tool-id="${CSS.escape(pending.toolUseId)}"]`) : null;
    if (pending.toolUseId && !toolTarget) return;
    pendingPulseRef.current = null;
    clearHighlight();
    const target = pending.toolUseId
      ? toolTarget!
      : pending.memberMessageId
        ? row.querySelector(`#message-${CSS.escape(pending.memberMessageId)}, [data-message-id="${CSS.escape(pending.memberMessageId)}"]`) ?? row
        : row.querySelector('.message') ?? row;
    highlightedTargetRef.current = target;
    target.classList.add('jump-highlight');
    pulseTimerRef.current = window.setTimeout(() => {
      target.classList.remove('jump-highlight');
      if (highlightedTargetRef.current === target) highlightedTargetRef.current = null;
      pulseTimerRef.current = 0;
    }, 1500);
  }, [clearHighlight, conversationId]);

  useEffect(() => () => {
    pendingPulseRef.current = null;
    clearHighlight();
  }, [clearHighlight]);

  useLayoutEffect(() => {
    pendingPulseRef.current = null;
    clearHighlight();
  }, [conversationId, clearHighlight]);


  const pulseIfMounted = useCallback((key: string) => {
    const row = Array.from(scrollerRef.current?.querySelectorAll<HTMLDivElement>('[data-render-unit-key]') ?? [])
      .find((candidate) => candidate.dataset['renderUnitKey'] === key);
    if (row) pulseMountedRow(key, row);
  }, [pulseMountedRow]);

  useEffect(() => {
    const scroller = scrollerRef.current;
    if (!sourceToolId || !scroller) return;
    const applyPendingPulse = () => {
      const pending = pendingPulseRef.current;
      if (pending) pulseIfMounted(pending.key);
    };
    const observer = new MutationObserver(applyPendingPulse);
    observer.observe(scroller, { childList: true, subtree: true });
    applyPendingPulse();
    return () => observer.disconnect();
  }, [sourceToolId, pulseIfMounted]);

  const scrollToUnitIndex = useCallback((
    unitIndex: number,
    memberMessageId?: string,
    toolUseId?: string,
  ) => {
    const unit = historicalUnits[unitIndex];
    if (!unit) return;
    dispatchScrollEvent({ type: 'navigationJumped' });
    clearHighlight();
    pendingPulseRef.current = {
      conversationId,
      key: unit.key,
      ...(memberMessageId ? { memberMessageId } : {}),
      ...(toolUseId ? { toolUseId } : {}),
    };
    if (toolUseId || memberMessageId) {
      const targetSelector = toolUseId
        ? `[data-tool-id="${CSS.escape(toolUseId)}"]`
        : `#message-${CSS.escape(memberMessageId!)}, [data-message-id="${CSS.escape(memberMessageId!)}"]`;
      transcriptRef.current?.scrollToIndex(unitIndex, 'start', 0, targetSelector);
    } else {
      transcriptRef.current?.scrollToIndex(unitIndex, 'start');
    }
    pulseIfMounted(unit.key);
  }, [historicalUnits, clearHighlight, conversationId, dispatchScrollEvent, pulseIfMounted]);

  const findUnitIndexByMessageId = useCallback(
    (messageId: string) => findHistoricalUnitIndexByMessageId(historicalUnits, messageId),
    [historicalUnits],
  );

  const messageIdForHistoricalUnit = useCallback((unit: HistoricalUnit): string | null => {
    const firstAgentTurn = agentTurnsInHistoricalUnit(unit)[0];
    if (firstAgentTurn) return firstAgentTurn.agent.message_id;
    if ('message' in unit && 'message_id' in unit.message) return unit.message.message_id;
    return null;
  }, []);

  const scrollToMessageId = useCallback((messageId: string) => {
    if (messageId === sourceMessageId && requestedSourceToolId && !sourceToolId) return false;
    const location = findHistoricalUnitLocationByMessageId(historicalUnits, messageId);
    if (!location) return false;
    const unit = historicalUnits[location.unitIndex];
    const grouped = unit?.kind === 'tool_only_agent_turn_group';
    scrollToUnitIndex(
      location.unitIndex,
      grouped ? location.memberMessageId : undefined,
      (messageId === sourceMessageId ? sourceToolId : null) ?? (grouped ? location.toolUseId : undefined),
    );
    return true;
  }, [historicalUnits, requestedSourceToolId, scrollToUnitIndex, sourceMessageId, sourceToolId]);

  const revealedSourceRef = useRef<string | null>(null);
  useEffect(() => {
    const key = sourceMessageId && sourceToolId ? `${sourceMessageId}:${sourceToolId}` : null;
    if (!key) { revealedSourceRef.current = null; return; }
    if (transcriptPositioning.kind === 'positioning' && transcriptPositioning.command.kind === 'jump_to_message'
      && transcriptPositioning.command.targetMessageId === sourceMessageId) {
      revealedSourceRef.current = key;
      return;
    }
    if (revealedSourceRef.current !== key && sourceMessageId && scrollToMessageId(sourceMessageId)) {
      revealedSourceRef.current = key;
    }
  }, [sourceMessageId, sourceToolId, scrollToMessageId, transcriptPositioning]);

  const captureHistoryRestoreBasis = useCallback((readerIntent = false): RestoreBasis => {
    const machine = scrollMachineRef.current;
    // Same question as the acquisition guard, and it must be answered the same
    // way: a request admitted because the reader moved the viewport has to
    // carry the reader's anchor, or the prefix merge restores to the tail.
    if (!readerIntent && !readerMovedViewport(machine)) {
      return { kind: 'following_tail' };
    }
    const transcript = transcriptRef.current;
    if (readerIntent && !transcript?.physicalSnapshot().visibleRange) {
      transcript?.preserveViewportOnNextItemsChange();
      return { kind: 'reader_viewport' };
    }
    const anchor = transcript?.captureVisibleAnchor();
    if (!anchor) return { kind: 'following_tail' };
    const unit = historicalUnits[anchor.index];
    if (!unit || unit.key !== anchor.key) return { kind: 'following_tail' };
    const messageId = messageIdForHistoricalUnit(unit);
    if (!messageId) return { kind: 'following_tail' };
    return { kind: 'reader_anchor', messageId, viewportStartOffset: anchor.offset };
  }, [historicalUnits, messageIdForHistoricalUnit]);

  const requestEarlierHistory = useCallback((source: 'range' | 'upward-intent' | 'retry') => {
    const machine = scrollMachineRef.current;
    const ownsCurrentView = machine.kind === 'live' && machine.conversationId === conversationId;
    const readerMoved = ownsCurrentView && readerMovedViewport(machine);
    if (
      earlierHistoryRequestScheduledRef.current
      || !hasOlderMessages
      || loadingOlderMessages
      || !onLoadOlderMessages
      || (!ownsCurrentView && source !== 'retry')
      || (olderHistoryError && source !== 'retry')
      // Which signal noticed the boundary does not change who moved the
      // viewport to it. Find navigation scrolls rows into view directly,
      // without going through the transcript, so those writes look like
      // upward intent — and a positioning-owned search must not walk itself
      // backwards through history (REQ-MLRU-014).
      || (source !== 'retry' && !readerMoved)
    ) return;
    earlierHistoryRequestScheduledRef.current = true;
    const restoreBasis = captureHistoryRestoreBasis(source === 'upward-intent' || source === 'retry');
    const ownerViewKey = currentHistoryViewKey;
    cancelScheduledEarlierHistoryRef.current = scheduleDeferred(() => {
      cancelScheduledEarlierHistoryRef.current = null;
      if (currentHistoryViewKeyRef.current !== ownerViewKey) return;
      onLoadOlderMessages(restoreBasis);
    });
  }, [captureHistoryRestoreBasis, conversationId, currentHistoryViewKey, hasOlderMessages, loadingOlderMessages, olderHistoryError, onLoadOlderMessages]);
  requestEarlierHistoryRef.current = requestEarlierHistory;
  updateEarlierHistoryRestoreRef.current = () => {
    if (!loadingOlderMessages || !onUpdateOlderMessagesRestore) return;
    onUpdateOlderMessagesRestore(captureHistoryRestoreBasis(true));
  };

  useEffect(() => {
    cancelScheduledEarlierHistoryRef.current?.();
    cancelScheduledEarlierHistoryRef.current = null;
    earlierHistoryRequestScheduledRef.current = false;
  }, [conversationId, currentHistoryViewKey]);

  useEffect(() => () => {
    cancelScheduledEarlierHistoryRef.current?.();
    cancelScheduledEarlierHistoryRef.current = null;
  }, []);

  useEffect(() => {
    if (!hasOlderMessages || olderHistoryError) earlierHistoryRequestScheduledRef.current = false;
  }, [hasOlderMessages, olderHistoryError]);

  const returnToReactionSource = useReactionSourceReturn({
    scopeKey: reactionScopeKey ?? conversationId ?? slug ?? '__empty__',
    historyKey: currentHistoryViewKey,
    loading: loadingOlderMessages,
    hasOlder: hasOlderMessages,
    error: olderHistoryError,
    locate: (source) => {
      const matches = (message: Message) => source.occurrenceToken
        ? (message.display_data as { productOccurrenceToken?: string } | null)?.productOccurrenceToken === source.occurrenceToken
        : message.message_id === source.messageId;
      const index = historicalUnits.findIndex((unit) => agentTurnsInHistoricalUnit(unit).some((turn) => matches(turn.agent)));
      if (index < 0) return false;
      dispatchScrollEvent({ type: 'navigationJumped' });
      transcriptRef.current?.scrollToIndex(index, 'start', 72, (row) => restoreReactionRange(source, row));
      return true;
    },
    loadOlder: onLoadOlderMessages ? async () => {
      cancelScheduledEarlierHistoryRef.current?.();
      cancelScheduledEarlierHistoryRef.current = null;
      earlierHistoryRequestScheduledRef.current = true;
      transcriptRef.current?.preserveViewportOnNextItemsChange();
      await onLoadOlderMessages({ kind: 'reader_viewport' });
    } : undefined,
  });

  const scrollTranscriptBy = useCallback((delta: number) => {
    transcriptRef.current?.scrollBy(delta);
  }, []);

  useImperativeHandle(
    ref,
    () => ({ scrollToUnitIndex, scrollToMessageId, captureHistoryRestoreBasis }),
    [captureHistoryRestoreBasis, scrollToMessageId, scrollToUnitIndex],
  );

  const applyTranscriptPositioningEffects = useCallback((effects: TranscriptPositioningEffect[]) => {
    for (const effect of effects) {
      switch (effect.type) {
        case 'resolve_target': {
          viewAnchorCommandOwnerRef.current = viewAnchorIntentRef.current ? { key: effect.commandKey, scope: viewAnchorIntentRef.current.scope } : null;
          const targetIndex = findUnitIndexByMessageId(effect.targetMessageId);
          dispatchTranscriptPositioningRef.current(
            targetIndex < 0 || (effect.command.kind === 'jump_to_message' && effect.targetMessageId === sourceMessageId && requestedSourceToolId !== null && sourceToolId === null)
              ? { type: 'target_missing', commandKey: effect.commandKey }
              : { type: 'target_resolved', commandKey: effect.commandKey, targetIndex },
          );
          break;
        }
        case 'position': {
          const command = effect.command;
          const selectedToolId = command.kind === 'jump_to_message' && command.targetMessageId === sourceMessageId ? sourceToolId : null;
          if (command.kind === 'jump_to_message') {
            const unit = historicalUnits[effect.targetIndex];
            if (unit) {
              dispatchScrollEvent({ type: 'navigationJumped' });
              clearHighlight();
              const location = findHistoricalUnitLocationByMessageId(historicalUnits, command.targetMessageId);
              pendingPulseRef.current = {
                conversationId,
                key: unit.key,
                ...(unit.kind === 'tool_only_agent_turn_group' && location
                  ? { memberMessageId: location.memberMessageId }
                  : {}),
                ...((selectedToolId || (unit.kind === 'tool_only_agent_turn_group' && location?.toolUseId))
                  ? { toolUseId: selectedToolId ?? location!.toolUseId }
                  : {}),
              };
              const grouped = unit.kind === 'tool_only_agent_turn_group';
              const targetSelector = selectedToolId || (grouped && location?.toolUseId)
                ? `[data-tool-id="${CSS.escape(selectedToolId ?? location!.toolUseId!)}"]`
                : grouped && location
                  ? `#message-${CSS.escape(location.memberMessageId)}, [data-message-id="${CSS.escape(location.memberMessageId)}"]`
                  : undefined;
              if (targetSelector) {
                transcriptRef.current?.scrollToOwnedIndex(
                  effect.commandKey,
                  effect.targetIndex,
                  effect.align,
                  effect.viewportStartOffset,
                  targetSelector,
                );
              } else if (effect.viewportStartOffset === undefined) {
                transcriptRef.current?.scrollToOwnedIndex(effect.commandKey, effect.targetIndex, effect.align);
              } else {
                transcriptRef.current?.scrollToOwnedIndex(
                  effect.commandKey,
                  effect.targetIndex,
                  effect.align,
                  effect.viewportStartOffset,
                );
              }
              pulseIfMounted(unit.key);
            }
          } else {
            continuityRestoreInFlightRef.current = true;
            transcriptRef.current?.scrollToOwnedIndex(
              effect.commandKey, effect.targetIndex, effect.align, effect.viewportStartOffset, undefined,
              'continuity',
            );
          }
          const physicalTargetSelector = effect.command.kind === 'jump_to_message'
            ? (() => {
                const location = findHistoricalUnitLocationByMessageId(
                  historicalUnits,
                  effect.command.targetMessageId,
                );
                const unit = historicalUnits[effect.targetIndex];
                if (selectedToolId) return `[data-tool-id="${CSS.escape(selectedToolId)}"]`;
                if (unit?.kind !== 'tool_only_agent_turn_group' || !location) return undefined;
                return location.toolUseId
                  ? `[data-tool-id="${CSS.escape(location.toolUseId)}"]`
                  : `#message-${CSS.escape(location.memberMessageId)}, [data-message-id="${CSS.escape(location.memberMessageId)}"]`;
              })()
            : undefined;
          const physicalSnapshot = transcriptRef.current?.physicalSnapshot(
            effect.targetIndex,
            physicalTargetSelector,
          )
            ?? lastPhysicalSnapshotRef.current
            ?? { renderedRange: null, visibleRange: null, viewportTop: 0, layoutRevision: 0, targetIndex: effect.targetIndex, targetOffset: null };
          lastPhysicalSnapshotRef.current = physicalSnapshot;
          dispatchTranscriptPositioningRef.current({
            type: 'position_issued',
            commandKey: effect.commandKey,
            targetIndex: effect.targetIndex,
            layoutRevision: physicalSnapshot.layoutRevision,
          });
          dispatchTranscriptPositioningRef.current({
            type: 'physical_observed',
            commandKey: effect.commandKey,
            range: physicalSnapshot.visibleRange,
            actualOffset: command.kind === 'restore_after_prefix_expansion'
              ? physicalSnapshot.targetOffset ?? null
              : null,
            layoutRevision: physicalSnapshot.layoutRevision,
            targetMeasured: physicalSnapshot.targetMeasured ?? false,
          });
          break;
        }
        case 'finish':
          if (viewAnchorCommandOwnerRef.current?.key === effect.commandKey) {
            viewAnchorTerminalRef.current = { scope: viewAnchorCommandOwnerRef.current.scope, command: effect.command, result: effect.result };
          }
          if (effect.result === 'applied') transcriptRef.current?.completePosition(effect.commandKey);
          if (effect.result === 'superseded') transcriptRef.current?.cancelPosition(effect.commandKey);
          if (effect.command.kind === 'restore_after_prefix_expansion') {
            continuityRestoreInFlightRef.current = false;
          }
          onHistoryScrollCommandHandled?.({ commandKey: effect.commandKey, result: effect.result });
          break;
      }
    }
  }, [clearHighlight, conversationId, dispatchScrollEvent, findUnitIndexByMessageId, historicalUnits, onHistoryScrollCommandHandled, pulseIfMounted, requestedSourceToolId, sourceMessageId, sourceToolId]);

  const dispatchTranscriptPositioning = useCallback((event: TranscriptPositioningEvent) => {
    if (event.type === 'user_interrupted' || event.type === 'executor_detached') transcriptRef.current?.interruptPosition();
    if ((event.type === 'physical_observed' || event.type === 'position_issued' || event.type === 'target_resolved' || event.type === 'target_missing')
      && event.commandKey !== authoritativePositioningKey) return;
    const next = reduceTranscriptPositioning(transcriptPositioningStateRef.current, event);
    transcriptPositioningStateRef.current = next.state;
    applyTranscriptPositioningEffects(next.effects);
  }, [applyTranscriptPositioningEffects, authoritativePositioningKey]);
  dispatchTranscriptPositioningRef.current = dispatchTranscriptPositioning;

  useLayoutEffect(() => {
    const attachEpoch = executorAttachEpochRef.current + 1;
    executorAttachEpochRef.current = attachEpoch;
    cancelPendingExecutorDetachRef.current?.();
    cancelPendingExecutorDetachRef.current = null;
    return () => {
      const cancel = scheduleDeferred(() => {
        if (executorAttachEpochRef.current !== attachEpoch) return;
        cancelPendingExecutorDetachRef.current = null;
        dispatchTranscriptPositioningRef.current({ type: 'executor_detached' });
      });
      cancelPendingExecutorDetachRef.current = cancel;
    };
  }, []);

  useLayoutEffect(() => {
    const nextView = transcriptPositioning.kind === 'idle' ? transcriptPositioning.view : transcriptPositioning.command.view;
    const nextViewKey = historyViewKey(nextView);
    if (transcriptPositioningViewKeyRef.current !== nextViewKey) {
      lastPhysicalSnapshotRef.current = null;
      transcriptPositioningViewKeyRef.current = nextViewKey;
    }
    dispatchTranscriptPositioning({ type: 'input_changed', input: transcriptPositioning });
  }, [dispatchTranscriptPositioning, transcriptPositioning]);

  const clearFindRowMatches = useCallback(() => {
    const scroller = scrollerRef.current;
    if (!scroller) return;
    scroller.querySelectorAll('.viewer-find-row-match, .viewer-find-row-match--active')
      .forEach((element) => element.classList.remove('viewer-find-row-match', 'viewer-find-row-match--active'));
  }, []);

  useEffect(() => {
    clearFindRowMatches();
    const match = activeFindMatchRef.current;
    if (!match) return undefined;
    const activeRow = match.kind === 'header-text' ? systemPromptRef.current : findRowByKey(match.unitKey);
    activeRow?.classList.add('viewer-find-row-match', 'viewer-find-row-match--active');
  }, [activeFindMatch, clearFindRowMatches, findRowByKey]);

  useEffect(() => {
    const match = activeFindMatchRef.current;
    if (!match || handledFindRevealVersion.current === findRevealVersion) return undefined;
    handledFindRevealVersion.current = findRevealVersion;
    dispatchScrollEvent({ type: 'navigationJumped' });
    if (match.kind === 'header-text') {
      setPendingRevealRequest(null);
      const timers = [0, 80, 220].map((delay) => window.setTimeout(() => {
        const header = systemPromptRef.current;
        if (!header || activeFindMatchRef.current?.kind !== 'header-text') return;
        clearFindRowMatches();
        header.classList.add('viewer-find-row-match', 'viewer-find-row-match--active');
        header.scrollIntoView({ block: 'center' });
      }, delay));
      return () => timers.forEach(clearTimeout);
    }
    const requestFragmentReveal = (unitMatch: typeof match) => {
      if (!unitMatch.fragmentId) {
        setPendingRevealRequest(null);
        return;
      }
      const source = findSourcesRef.current.find((candidate) => candidate.id === unitMatch.sourceId);
      const revealTarget: ConversationFragmentRevealTarget = source?.revealTarget ?? { kind: 'agent-text', key: unitMatch.fragmentId };
      setPendingRevealRequest({
        unitKey: unitMatch.unitKey,
        fragmentId: unitMatch.fragmentId,
        revealTarget,
        nonce: Date.now(),
      });
    };
    requestFragmentReveal(match);
    transcriptRef.current?.scrollToIndex(match.unitIndex, 'start');
    const timers = [80, 220, 500].map((delay) => window.setTimeout(() => {
      const unitMatch = activeFindMatchRef.current;
      if (!unitMatch || unitMatch.kind !== 'unit-text') return;
      requestFragmentReveal(unitMatch);
      const row = findRowByKey(unitMatch.unitKey);
      if (!row) return;
      clearFindRowMatches();
      row.classList.add('viewer-find-row-match', 'viewer-find-row-match--active');
      row.scrollIntoView({ block: 'center' });
      if (unitMatch.fragmentId) {
        const source = findSourcesRef.current.find((candidate) => candidate.id === unitMatch.sourceId);
        const revealTarget = source?.revealTarget ?? { kind: 'agent-text' as const, key: unitMatch.fragmentId };
        const fragment = findConversationFragmentElement(row, unitMatch.fragmentId, revealTarget);
        const target = fragment?.querySelector('[data-viewer-find-active-target]') ?? fragment;
        target?.scrollIntoView({ block: 'center' });
      }
    }, delay));
    return () => {
      timers.forEach(clearTimeout);
      setPendingRevealRequest(null);
    };
  }, [activeFindMatchId, findRevealVersion, clearFindRowMatches, dispatchScrollEvent, findRowByKey]);

  useEffect(() => {
    if (findOpen || activeScope !== findScopeId) return;
    clearFindRowMatches();
  }, [activeScope, clearFindRowMatches, findOpen, findScopeId]);

  const handleRangeChanged = useCallback((snapshot: VirtualTranscriptRangeChange) => {
    const visibleRange = snapshot.visibleRange;
    const renderedRange = snapshot.renderedRange;
    lastPhysicalSnapshotRef.current = snapshot;
    if (!visibleRange && !renderedRange) return;
    firstVisibleUnitIndexRef.current = visibleRange?.startIndex ?? renderedRange!.startIndex;
    const active = transcriptPositioningStateRef.current.active;
    const phase = transcriptPositioningStateRef.current.phase;
    if (active && phase?.kind === 'awaiting_physical') {
      const transcript = transcriptRef.current;
      const physicalSnapshot = transcript ? transcript.physicalSnapshot(phase.targetIndex) : snapshot;
      dispatchTranscriptPositioningRef.current({
        type: 'physical_observed',
        commandKey: active.key,
        range: physicalSnapshot.visibleRange,
        actualOffset: active.command.kind === 'restore_after_prefix_expansion'
          ? physicalSnapshot.targetOffset ?? null
          : null,
        layoutRevision: physicalSnapshot.layoutRevision,
        targetMeasured: physicalSnapshot.targetMeasured ?? false,
      });
    }
    if (visibleRange) {
      onVisibleRangeChange?.(visibleRange);
      if (visibleRange.startIndex <= 2) requestEarlierHistory('range');
    }
  }, [onVisibleRangeChange, requestEarlierHistory]);

  const toggleSystemPrompt = useCallback(() => {
    if (!systemPromptExpanded) onSystemPromptExpand?.();
    setSystemPromptExpanded(!systemPromptExpanded);
  }, [onSystemPromptExpand, systemPromptExpanded]);


  const itemContent = useCallback(
    (unit: RenderUnit) => (
      <div
        className="virtual-transcript-row"
        data-render-unit-key={unit.key}
        ref={(row) => pulseMountedRow(unit.key, row)}
      >
        {renderUnit(
          unit,
          slug,
          onOpenFile,
                filePathRootDir,
          onRetry,
          onCancelSteering,
          workScopeKey,
          toolActivity,
          unit.kind !== 'sub_agent_status'
            && unit.kind !== 'streaming_agent'
            && agentTurnsInHistoricalUnit(unit).some((member) => member.key === latestAgentKey),
          sourceRevealRequest?.unitKey === unit.key ? sourceRevealRequest : pendingRevealRequest && pendingRevealRequest.unitKey === unit.key ? pendingRevealRequest : null,
          activeFindHighlight && activeFindHighlight.unitKey === unit.key
            ? (
                activeFindRevealTarget?.kind === 'agent-text'
                || activeFindRevealTarget?.kind === 'message-attachment'
                || activeFindRevealTarget?.kind === 'message-text'
                || activeFindRevealTarget?.kind === 'tool-use-input'
                || activeFindRevealTarget?.kind === 'tool-result-read-file'
                || activeFindRevealTarget?.kind === 'tool-result-browser-profile'
                || activeFindRevealTarget?.kind === 'tool-result-patch'
                || activeFindRevealTarget?.kind === 'tool-result-terminal'
                || activeFindRevealTarget?.kind === 'subagent-card'
                || (activeFindRevealTarget && 'key' in activeFindRevealTarget && (
                  activeFindRevealTarget.kind === 'tool-result-search'
                  || activeFindRevealTarget.kind === 'tool-result-keyword-search'
                ))
              )
              ? activeFindHighlight
              : null
            : null,
          handleRevealHandled,
        )}
      </div>
    ),
    [slug, onOpenFile, filePathRootDir, onRetry, onCancelSteering, workScopeKey, toolActivity, latestAgentKey, sourceRevealRequest, pendingRevealRequest, activeFindHighlight, activeFindRevealTarget, handleRevealHandled, pulseMountedRow],
  );

  const computeItemKey = useCallback(
    (unit: RenderUnit) => unit.key,
    [],
  );

  return (
    <main id="main-area" className="chat-main-area">
      {findOpen && (
        <>
          {slug && <OpenFindStreamingBuffer slug={slug} onChange={setFindStreamingBuffer} />}
          <FindBar
            query={findQuery}
            activeIndex={activeFindIndex}
            matchCount={findSession?.matches.length ?? 0}
            focusVersion={findSession?.focusVersion ?? 0}
            onQueryChange={changeFindQuery}
            onNext={nextFindMatch}
            onPrevious={previousFindMatch}
            onClose={closeFind}
          />
        </>
      )}
      <section id="chat-view" className="view active">
        {olderHistoryError && hasOlderMessages && onLoadOlderMessages && (
          <div role="alert">
            <span>Could not load earlier history: {olderHistoryError}</span>
            <button type="button" onClick={() => requestEarlierHistory('retry')}>
              Retry
            </button>
          </div>
        )}
        {olderHistoryError && !hasOlderMessages && (
          <div role="alert">Could not load earlier history: {olderHistoryError}</div>
        )}
        <MessageReviewEnabledContext.Provider value={enableMessageSidepanel}>
          <VirtualTranscript
            key={conversationId ?? '__empty__'}
            ref={transcriptRef}
            scrollerId="messages"
            positioningViewKey={currentHistoryViewKey}
            positioningAuthority={authoritativePositioningKey === null
              ? { kind: 'absent' }
              : { kind: 'command', commandKey: authoritativePositioningKey }}
            ariaLabel="Conversation transcript"
            scrollerRef={handleScrollerRef}
            items={allUnits}
            renderItem={itemContent}
            getKey={computeItemKey}
            initialTail={allUnits.length > 0}
            estimatedExtent={120}
            overscan={600}
            onPinnedChange={handlePinnedStateChange}
            onTotalExtentChange={handleTotalListHeightChanged}
            onRangeChange={handleRangeChanged}
            header={systemPrompt !== undefined || systemPromptError || systemPromptLoading ? (
              <SystemPromptHeader
                systemPrompt={systemPrompt}
                error={systemPromptError}
                loading={systemPromptLoading}
                expanded={systemPromptExpanded}
                onToggle={toggleSystemPrompt}
                contentRef={systemPromptRef}
                activeHighlight={activeSystemPromptHighlight}
              />
            ) : null}
            marginSlot={marginSlot}
            empty={<EmptyTranscriptState />}
            className="message-virtual-transcript"
          />
        </MessageReviewEnabledContext.Provider>
      </section>
      {!isEmpty && hasUnreadTailContent && (
        <button className="jump-to-newest" onClick={scrollToNewest}>
          ↓ New messages
        </button>
      )}
      <FilePathContextMenu />
      <InlineMessageReaction
        scopeKey={reactionScopeKey ?? conversationId ?? slug ?? '__empty__'}
        messages={messages}
        destination={reactionDestination}
        returnToSource={returnToReactionSource}
        scrollTranscriptBy={scrollTranscriptBy}
      />
      <MessageContextMenu
        messages={messages}
        enableMessageSidepanel={enableMessageSidepanel}
        enableMessageFullscreen={enableMessageFullscreen}
      />
    </main>
  );
}

export const MessageList = memo(forwardRef(MessageListImpl));
