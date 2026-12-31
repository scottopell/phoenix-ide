/**
 * TaskApprovalReader Component
 *
 * Renders a task for approval. The user MUST choose one of:
 * Approve, Discard, or Send Feedback. The overlay cannot be dismissed
 * by Escape, back button, or clicking outside.
 *
 * Annotations use the same long-press idiom as the file viewer, but this
 * component is intentionally separate from the MetaViewer file-review stack
 * (local approval-feedback notes, not the conversation ReviewNotesContext; a
 * non-dismissible phase overlay, not a viewer slot). See specs/prose-feedback/
 * for the rationale. Plan content comes from ConversationState, not from disk.
 */

import { Children, cloneElement, isValidElement, useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { compactionPressureScale } from '../utils/compactionThreshold';
import ReactMarkdown from 'react-markdown';
import type { Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { SyntaxHighlighter, oneDark } from '../utils/syntaxHighlighter';
import { MermaidDiagram } from './MermaidDiagram';
import { ConversationMarkdownAnchor } from './conversationMarkdown';
import { CONVERSATION_MARKDOWN_URL_TRANSFORM, remarkConversationTranscriptLinks } from './conversationMarkdownImages';
import { useScopedFootnoteProps } from '../utils/footnoteScope';
import './TaskApprovalReader.css';
import { generateUUID } from '../utils/uuid';
import type { TaskApprovalHandoff } from '../api';
import { useRegisterFocusScope } from '../hooks/useFocusScope';
import {
  FindBar,
  activeSessionMatchIndex,
  buildBlockSearchProjection,
  buildMarkdownDisplayBlocks,
  createSurfaceKey,
  projectionMatchesToSessionMatches,
  useFindSession,
  useViewerFindKeyboardShortcut,
  type BlockSearchMatchTarget,
  type FindSessionCommand,
} from './viewer-find';
import {
  X,
  MessageSquare,
  MessageSquarePlus,
  Trash2,
  Send,
  ChevronDown,
  Check,
  Loader2,
} from 'lucide-react';
import { QUOTED_LINE_MAX_UNITS, safePrefix } from '../utils/textBounds';

// Reuse ReviewNote type shape
interface ReviewNote {
  id: string;
  lineNumber: number;
  lineContent: string;
  note: string;
  timestamp: number;
}

const formatTaskApprovalContextPercent = (used: number, max: number): string => {
  if (max <= 0) return '0%';
  const percent = Math.min(Math.max((used / max) * 100, 0), 100);
  return `${Math.round(percent)}%`;
};

type TaskApprovalContextRecommendation = 'continue-here' | 'compact' | 'either';

function getTaskApprovalContextRecommendation(percent: number): {
  kind: TaskApprovalContextRecommendation;
  label: string;
} {
  if (percent < 60) return { kind: 'continue-here', label: 'Continue recommended' };
  if (percent < 82) return { kind: 'either', label: 'Either path is fine' };
  if (percent < 94) return { kind: 'compact', label: 'Compact and continue recommended' };
  return { kind: 'compact', label: 'Compact and continue strongly recommended' };
}

export interface TaskApprovalReaderProps {
  title: string;
  priority: string;
  plan: string;
  contextWindowUsed?: number | undefined;
  modelContextWindow?: number | undefined;
  /** Used tokens at which this conversation compacts; defaults to 90% of the window. */
  continuationThreshold?: number | undefined;
  approvalError?: string | null | undefined;
  mutationEnabled?: boolean;
  onApprove: (handoff: TaskApprovalHandoff) => void;
  onReject: () => void;
  onSendFeedback: (annotations: string) => void;
}

// Long-press hook (same as ProseReader)
function useLongPress(
  onLongPress: (lineNumber: number, lineContent: string) => void,
  threshold = 500,
  movementThreshold = 10
) {
  const timerRef = useRef<number | null>(null);
  const startPosRef = useRef<{ x: number; y: number } | null>(null);

  const cancel = useCallback(() => {
    if (timerRef.current) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    startPosRef.current = null;
  }, []);

  const start = useCallback(
    (
      e: React.TouchEvent | React.MouseEvent,
      lineNumber: number,
      lineContent: string
    ) => {
      const touch = 'touches' in e ? e.touches[0] : undefined;
      const pos = touch
        ? { x: touch.clientX, y: touch.clientY }
        : { x: (e as React.MouseEvent).clientX, y: (e as React.MouseEvent).clientY };

      startPosRef.current = pos;

      timerRef.current = window.setTimeout(() => {
        if ('vibrate' in navigator) {
          navigator.vibrate(50);
        }
        onLongPress(lineNumber, lineContent);
        cancel();
      }, threshold);
    },
    [onLongPress, threshold, cancel]
  );

  const move = useCallback(
    (e: React.TouchEvent | React.MouseEvent) => {
      if (!startPosRef.current) return;

      const touch = 'touches' in e ? e.touches[0] : undefined;
      const pos = touch
        ? { x: touch.clientX, y: touch.clientY }
        : { x: (e as React.MouseEvent).clientX, y: (e as React.MouseEvent).clientY };

      const deltaX = Math.abs(pos.x - startPosRef.current.x);
      const deltaY = Math.abs(pos.y - startPosRef.current.y);

      if (deltaX > movementThreshold || deltaY > movementThreshold) {
        cancel();
      }
    },
    [movementThreshold, cancel]
  );

  const end = useCallback(() => {
    cancel();
  }, [cancel]);

  return { start, move, end };
}

// Annotatable block wrapper
interface AnnotatableBlockProps {
  as?: React.ElementType;
  lineNumber: number;
  lineContent: string;
  onAnnotate: (lineNumber: number, lineContent: string) => void;
  isHighlighted?: boolean;
  lineRef?: (el: HTMLElement | null) => void;
  className?: string;
  children?: React.ReactNode;
  [key: string]: unknown;
}

function AnnotatableBlock({
  as: Tag = 'div',
  lineNumber,
  lineContent,
  onAnnotate,
  isHighlighted,
  lineRef,
  className,
  children,
  ...rest
}: AnnotatableBlockProps) {
  
  const { start, move, end } = useLongPress(onAnnotate);
  const cls = [
    'annotatable',
    className,
    isHighlighted && 'annotatable--highlighted',
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <Tag
      ref={(el: HTMLElement | null) => lineRef?.(el)}
      className={cls}
      onTouchStart={(e: React.TouchEvent) => start(e, lineNumber, lineContent)}
      onTouchMove={move}
      onTouchEnd={end}
      onMouseDown={(e: React.MouseEvent) => start(e, lineNumber, lineContent)}
      onMouseMove={move}
      onMouseUp={end}
      onMouseLeave={end}
      data-line={lineNumber}
      {...rest}
    >
      {children}
      <button
        className="annotatable__btn"
        onClick={(e: React.MouseEvent) => {
          e.stopPropagation();
          onAnnotate(lineNumber, lineContent);
        }}
        aria-label={`Add note to line ${lineNumber}`}
        title="Add note"
      >
        <MessageSquarePlus size={14} />
      </button>
    </Tag>
  );
}

function renderFindFragments(
  text: string,
  matches: readonly { start: number; end: number; occurrenceIndex: number }[],
  activeOccurrence: number,
): React.ReactNode[] {
  if (matches.length === 0) return [text];
  const fragments: React.ReactNode[] = [];
  let cursor = 0;
  matches.forEach((match) => {
    const start = Math.max(match.start, cursor);
    if (start > cursor) fragments.push(text.slice(cursor, start));
    if (match.end <= start) return;
    fragments.push(
      <mark
        key={`${match.start}-${match.end}-${match.occurrenceIndex}`}
        className={match.occurrenceIndex === activeOccurrence ? 'viewer-find-match viewer-find-match--active' : 'viewer-find-match'}
        data-find-occurrence={match.occurrenceIndex}
      >
        {text.slice(start, match.end)}
      </mark>
    );
    cursor = match.end;
  });
  if (cursor < text.length) fragments.push(text.slice(cursor));
  return fragments;
}

function renderedInlineTextLength(node: React.ReactNode): number {
  let length = 0;
  Children.forEach(node, (child) => {
    if (typeof child === 'string' || typeof child === 'number') {
      length += String(child).length;
      return;
    }
    if (isValidElement<{ children?: React.ReactNode }>(child)) {
      length += renderedInlineTextLength(child.props.children);
    }
  });
  return length;
}

function isReactMarkdownInlineElement(
  element: React.ReactElement<{
    children?: React.ReactNode;
    node?: { tagName?: string; type?: string };
  }>,
): boolean {
  return ['a', 'code', 'strong', 'em', 'del', 'span'].includes(element.props.node?.tagName ?? '');
}

function isDecoratableInlineElement(
  element: React.ReactElement<{
    children?: React.ReactNode;
    node?: { tagName?: string; type?: string };
  }>,
): boolean {
  if (element.type === 'mark') return false;
  if (isReactMarkdownInlineElement(element)) return true;
  return typeof element.type === 'string'
    && ['a', 'code', 'strong', 'em', 'del', 'span'].includes(element.type);
}

function decorateFindChildren(
  children: React.ReactNode,
  matches: readonly { start: number; end: number; occurrenceIndex: number }[],
  activeOccurrence: number,
): React.ReactNode {
  let cursor = 0;
  const decorate = (node: React.ReactNode): React.ReactNode => Children.map(node, (child) => {
    if (typeof child === 'string' || typeof child === 'number') {
      const text = String(child);
      const start = cursor;
      cursor += text.length;
      const localMatches = matches
        .filter((match) => match.start < cursor && match.end > start)
        .map((match) => ({
          ...match,
          start: Math.max(0, match.start - start),
          end: Math.min(text.length, match.end - start),
        }));
      return localMatches.length > 0 ? renderFindFragments(text, localMatches, activeOccurrence) : child;
    }
    if (!isValidElement<{ children?: React.ReactNode; node?: { tagName?: string; type?: string } }>(child)) return child;
    if (!isDecoratableInlineElement(child)) {
      cursor += renderedInlineTextLength(child.props.children);
      return child;
    }
    return cloneElement(child, {}, decorate(child.props.children));
  });
  return decorate(children);
}

export function TaskApprovalReader({
  title,
  priority,
  plan,
  contextWindowUsed,
  modelContextWindow,
  continuationThreshold,
  approvalError,
  onApprove,
  mutationEnabled = true,
  onReject,
  onSendFeedback,
}: TaskApprovalReaderProps) {
  useRegisterFocusScope('task-approval');

  const [approvingHandoff, setApprovingHandoff] = useState<TaskApprovalHandoff | null>(null);
  const [notes, setNotes] = useState<ReviewNote[]>([]);
  const [annotatingLine, setAnnotatingLine] = useState<{
    lineNumber: number;
    lineContent: string;
  } | null>(null);
  const [noteInput, setNoteInput] = useState('');
  const [showNotesPanel, setShowNotesPanel] = useState(false);
  const [highlightedLine, setHighlightedLine] = useState<number | null>(null);
  const [discardConfirmOpen, setDiscardConfirmOpen] = useState(false);
  const hasUnsentNotes = notes.length > 0;
  const noteCountLabel = `${notes.length} note${notes.length !== 1 ? 's' : ''}`;

  const contextUsage =
    contextWindowUsed !== undefined && modelContextWindow !== undefined && modelContextWindow > 0
      ? Math.min(Math.max((contextWindowUsed / modelContextWindow) * 100, 0), 100)
      : null;
  const contextUsagePercent = contextUsage !== null
    ? formatTaskApprovalContextPercent(contextWindowUsed ?? 0, modelContextWindow ?? 0)
    : null;
  const contextRecommendation = contextUsage !== null
    ? getTaskApprovalContextRecommendation(
      contextUsage * compactionPressureScale(modelContextWindow ?? 0, continuationThreshold),
    )
    : null;

  const markdownDisplayBlocks = useMemo(() => buildMarkdownDisplayBlocks(plan, 'standard', false), [plan]);
  const scopedFootnotes = useScopedFootnoteProps();
  const findablePlanBlocks = useMemo(
    () => markdownDisplayBlocks.map((block) => ({ id: block.id, lineNumber: block.lineNumber, text: block.searchableText })),
    [markdownDisplayBlocks],
  );

  const noteInputRef = useRef<HTMLTextAreaElement>(null);
  const annotationBackdropPressed = useRef(false);
  const findButtonRef = useRef<HTMLButtonElement>(null);
  const lineRefs = useRef<Map<number, HTMLElement>>(new Map());
  const blockRefs = useRef<Map<string, HTMLElement>>(new Map());
  const registerBlockRef = useCallback((blockId: string, element: HTMLElement | null) => {
    if (element) blockRefs.current.set(blockId, element);
    else blockRefs.current.delete(blockId);
  }, []);

  // Focus note input when dialog opens
  useEffect(() => {
    if (annotatingLine && noteInputRef.current) {
      noteInputRef.current.focus();
    }
  }, [annotatingLine]);

  // Clear highlight after animation
  useEffect(() => {
    if (highlightedLine !== null) {
      const timer = setTimeout(() => setHighlightedLine(null), 2000);
      return () => clearTimeout(timer);
    }
    return undefined;
  }, [highlightedLine]);

  useEffect(() => {
    if (approvalError) {
      setApprovingHandoff(null);
    }
  }, [approvalError]);

  const handleAddNote = useCallback(() => {
    if (!annotatingLine || !noteInput.trim()) return;

    const note: ReviewNote = {
      id: generateUUID(),
      lineNumber: annotatingLine.lineNumber,
      lineContent: annotatingLine.lineContent,
      note: noteInput.trim(),
      timestamp: Date.now(),
    };

    setNotes((prev) => [...prev, note]);
    setAnnotatingLine(null);
    setNoteInput('');
  }, [annotatingLine, noteInput]);

  const handleLongPress = useCallback(
    (lineNumber: number, lineContent: string) => {
      annotationBackdropPressed.current = false;
      setAnnotatingLine({ lineNumber, lineContent });
      setNoteInput('');
    },
    []
  );

  const handleDeleteNote = useCallback((id: string) => {
    setNotes((prev) => prev.filter((n) => n.id !== id));
  }, []);

  const handleClearAll = useCallback(() => {
    setNotes([]);
    setShowNotesPanel(false);
  }, []);

  const handleJumpToLine = useCallback((lineNumber: number) => {
    const lineEl = lineRefs.current.get(lineNumber);
    if (lineEl) {
      lineEl.scrollIntoView({ behavior: 'smooth', block: 'center' });
      setHighlightedLine(lineNumber);
    }
    setShowNotesPanel(false);
  }, []);

  const revealFindTarget = useCallback((target: BlockSearchMatchTarget) => {
    queueMicrotask(() => {
      blockRefs.current.get(target.blockId)?.scrollIntoView({ behavior: 'smooth', block: 'center' });
      if (target.lineNumber > 0) setHighlightedLine(target.lineNumber);
    });
  }, []);
  const handleFindCommands = useCallback((commands: readonly FindSessionCommand<BlockSearchMatchTarget, HTMLElement | null>[]) => {
    commands.forEach((command) => {
      switch (command.kind) {
        case 'focus-query':
        case 'clear-decorations':
          break;
        case 'restore-focus':
          queueMicrotask(() => (command.focusOrigin ?? findButtonRef.current)?.focus());
          break;
        case 'reveal-match':
          revealFindTarget(command.target);
          break;
      }
    });
  }, [revealFindTarget]);
  const { state: findState, send: sendFind } = useFindSession<BlockSearchMatchTarget, HTMLElement | null>({
    onCommands: handleFindCommands,
  });
  const findSession = findState.status === 'open' ? findState : null;
  const findOpen = findSession !== null;
  const findQuery = findSession?.query ?? '';
  const findSurfaceKey = useMemo(() => createSurfaceKey(`task-approval:${plan}`), [plan]);
  const findProjection = useMemo(
    () => (findOpen ? buildBlockSearchProjection(findablePlanBlocks, findQuery) : { sources: [], matches: [] }),
    [findOpen, findablePlanBlocks, findQuery],
  );
  const findSessionMatches = useMemo(
    () => projectionMatchesToSessionMatches(findProjection.matches, (match) => `${match.sourceId}:${match.start}:${match.end}`),
    [findProjection.matches],
  );
  const activeFindIndex = findSession ? activeSessionMatchIndex(findSession.matches, findSession.activeMatchId) : -1;
  const openFind = useCallback(() => {
    const focusOrigin = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    sendFind({ type: 'open', surface: { key: findSurfaceKey, query: '', matches: [], focusOrigin } });
  }, [findSurfaceKey, sendFind]);
  const closeFind = useCallback(() => sendFind({ type: 'close' }), [sendFind]);

  // Block Escape from closing — note/dialog/discard/find each get precedence, but
  // the approval reader itself still cannot be dismissed by Escape.
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        if (annotatingLine) {
          setAnnotatingLine(null);
          return;
        }
        if (discardConfirmOpen) {
          setDiscardConfirmOpen(false);
          return;
        }
        if (findOpen) {
          closeFind();
          return;
        }
        return;
      }
      if (annotatingLine && (e.ctrlKey || e.metaKey) && e.key === 'Enter') {
        handleAddNote();
      }
    };

    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [annotatingLine, closeFind, discardConfirmOpen, findOpen, handleAddNote]);

  useViewerFindKeyboardShortcut({
    scopeId: 'task-approval',
    onOpen: openFind,
    dialogOpen: annotatingLine !== null || discardConfirmOpen,
  });
  useEffect(() => {
    if (!findOpen || findQuery.length === 0) return;
    sendFind({ type: 'replace-results', matches: findSessionMatches });
  }, [findOpen, findQuery, findSessionMatches, sendFind]);
  useEffect(() => {
    sendFind({ type: 'reset' });
  }, [findSurfaceKey, sendFind]);

  const handleFindQueryChange = useCallback((query: string) => sendFind({ type: 'set-query', query }), [sendFind]);
  const handleFindNext = useCallback(() => sendFind({ type: 'next' }), [sendFind]);
  const handleFindPrevious = useCallback(() => sendFind({ type: 'previous' }), [sendFind]);

  // Format and send notes (REQ-PF-009 format)
  const handleSendFeedback = useCallback(() => {
    if (notes.length === 0) return;

    const formatted =
      `Review notes for \`task\`:\n\n` +
      notes
        .map((n) => `> Line ${n.lineNumber}: \`${n.lineContent}\`\n${n.note}`)
        .join('\n\n');

    onSendFeedback(formatted);
    setNotes([]);
    setShowNotesPanel(false);
  }, [notes, onSendFeedback]);

  const handleDiscard = useCallback(() => {
    setDiscardConfirmOpen(true);
  }, []);

  const handleApprove = useCallback(
    (handoff: TaskApprovalHandoff) => {
      setApprovingHandoff(handoff);
      onApprove(handoff);
    },
    [onApprove]
  );

  const confirmDiscard = useCallback(() => {
    setDiscardConfirmOpen(false);
    onReject();
  }, [onReject]);

  // Render plan as markdown with annotatable blocks.
  const renderPlanMarkdown = useMemo(() => {
    const rawLines = plan.split('\n');
    const matchesByBlockId = new Map<string, Array<{ start: number; end: number; occurrenceIndex: number }>>();
    findProjection.matches.forEach((match, occurrenceIndex) => {
      const blockMatches = matchesByBlockId.get(match.target.blockId) ?? [];
      blockMatches.push({
        start: match.target.startOffset,
        end: match.target.endOffset,
        occurrenceIndex,
      });
      matchesByBlockId.set(match.target.blockId, blockMatches);
    });

    const claimDisplayBlock = (lineNumber: number, startOffset?: number, kind?: string): string => {
      const compatible = kind
        ? markdownDisplayBlocks.filter((block) => block.kind === kind)
        : markdownDisplayBlocks;
      const containing = startOffset === undefined
        ? []
        : compatible
            .filter((block) => block.sourceRange.start <= startOffset && startOffset < block.sourceRange.end)
            .sort((left, right) =>
              (left.sourceRange.end - left.sourceRange.start) - (right.sourceRange.end - right.sourceRange.start));
      const match = containing[0] ?? compatible.find((block) => block.lineNumber === lineNumber);
      return match?.id ?? `markdown:line:${lineNumber}`;
    };

    const annotatable = (Tag: React.ElementType, kind?: string, decorateChildren = true) =>
      ({
        children,
        node,
        ...props
      }: {
        children?: React.ReactNode;
        node?: {
          position?: {
            start?: { line?: number; offset?: number };
            end?: { line?: number; offset?: number };
          };
        };
        [key: string]: unknown;
      }) => {
        const ln = node?.position?.start?.line ?? 0;
        const startLine = (node?.position?.start?.line ?? 1) - 1;
        const endLine = (node?.position?.end?.line ?? startLine + 1) - 1;
        const rawLineContent = safePrefix(
          rawLines.slice(startLine, endLine + 1).join(' '),
          QUOTED_LINE_MAX_UNITS,
        );
        const blockId = claimDisplayBlock(ln, node?.position?.start?.offset, kind);
        const blockMatches = matchesByBlockId.get(blockId) ?? [];
        const shouldDecorateChildren = decorateChildren && blockMatches.length > 0;
        return (
          <AnnotatableBlock
            as={Tag}
            lineNumber={ln}
            lineContent={rawLineContent}
            onAnnotate={handleLongPress}
            className="viewer-markdown-block"
            isHighlighted={highlightedLine === ln}
            lineRef={(el) => {
              if (el) {
                lineRefs.current.set(ln, el);
                blockRefs.current.set(blockId, el);
              } else {
                lineRefs.current.delete(ln);
                blockRefs.current.delete(blockId);
              }
            }}
            {...props}
          >
            {shouldDecorateChildren
              ? decorateFindChildren(children, blockMatches, activeFindIndex)
              : children}
          </AnnotatableBlock>
        );
      };


    return (
      <ReactMarkdown
        remarkPlugins={[remarkGfm, remarkConversationTranscriptLinks]}
        remarkRehypeOptions={scopedFootnotes.remarkRehypeOptions}
        rehypePlugins={scopedFootnotes.rehypePlugins}
        urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
        components={
          {
            p: annotatable('p', 'paragraph'),
            h1: annotatable('h1', 'heading'),
            h2: annotatable('h2', 'heading'),
            h3: annotatable('h3', 'heading'),
            h4: annotatable('h4', 'heading'),
            h5: annotatable('h5', 'heading'),
            h6: annotatable('h6', 'heading'),
            td: annotatable('td', 'tableCell'),
            th: annotatable('th', 'tableCell'),
            li: annotatable('li'),
            blockquote: annotatable('blockquote', undefined, false),
            a: ConversationMarkdownAnchor,
            code: ({
              className,
              children,
              node,
              ...props
            }: {
              className?: string;
              children?: React.ReactNode;
              node?: {
                position?: {
                  start?: { line?: number; offset?: number };
                };
              };
              [key: string]: unknown;
            }) => {
              const match = /language-([^\s]+)/.exec(className || '');
              const language = match?.[1]?.toLowerCase();
              const codeText = String(children).replace(/\n$/, '');
              const lineNumber = node?.position?.start?.line ?? 0;
              const startOffset = node?.position?.start?.offset;
              const codeBlock = startOffset === undefined
                ? undefined
                : markdownDisplayBlocks.find((block) =>
                    block.kind === 'code'
                    && block.sourceRange.start <= startOffset
                    && startOffset < block.sourceRange.end);
              const codeBlockId = codeBlock?.id ?? `markdown:inline-code:${startOffset ?? lineNumber}`;
              const codeMatches = matchesByBlockId.get(codeBlockId) ?? [];
              const isBlockCode = codeBlock !== undefined;
              if (isBlockCode && language === 'mermaid') {
                return (
                  <div ref={(element) => registerBlockRef(codeBlockId, element)}>
                    {codeMatches.length > 0 ? (
                      <pre className="language-mermaid">
                        <code>{renderFindFragments(codeText, codeMatches, activeFindIndex)}</code>
                      </pre>
                    ) : (
                      <MermaidDiagram code={String(children)} />
                    )}
                  </div>
                );
              }
              if (isBlockCode) {
                return (
                  <div ref={(element) => registerBlockRef(codeBlockId, element)}>
                    {codeMatches.length > 0 ? (
                      <pre className={match ? `language-${match[1]}` : undefined}>
                        <code>{renderFindFragments(codeText, codeMatches, activeFindIndex)}</code>
                      </pre>
                    ) : match ? (
                      <SyntaxHighlighter
                        style={oneDark}
                        language={match[1]}
                        PreTag="div"
                        {...props}
                      >
                        {codeText}
                      </SyntaxHighlighter>
                    ) : (
                      <pre><code {...props}>{codeText}</code></pre>
                    )}
                  </div>
                );
              }
              return <code className={className} {...props}>{children}</code>;
            },
          } as unknown as Components
        }
      >
        {plan}
      </ReactMarkdown>
    );
  }, [plan, highlightedLine, handleLongPress, findProjection.matches, activeFindIndex, markdownDisplayBlocks, registerBlockRef, scopedFootnotes]);

  return (
    <div className="task-approval-reader">
      {/* Header */}
      <div className="task-approval-header">
        <div className="task-approval-title-row">
          <h2 className="task-approval-title">{title}</h2>
          <span className="task-approval-priority">{priority}</span>
        </div>
        <div className="task-approval-header-actions">
          {notes.length > 0 && (
            <button
              className="task-approval-badge"
              onClick={() => setShowNotesPanel(!showNotesPanel)}
              aria-label={`${notes.length} notes`}
            >
              <MessageSquare size={18} />
              <span>{notes.length}</span>
            </button>
          )}
          <button
            ref={findButtonRef}
            className="task-approval-badge"
            onClick={openFind}
            aria-label="Find in task approval"
            title="Find in task approval"
          >
            Find
          </button>
          <button
            className="task-approval-header-discard"
            onClick={handleDiscard}
            aria-label="Discard task"
            disabled={!mutationEnabled}
            title="Discard task"
          >
            <X size={18} />
          </button>
        </div>
      </div>

      {findOpen && (
        <FindBar
          query={findQuery}
          activeIndex={activeFindIndex}
          matchCount={findSession?.matches.length ?? 0}
          focusVersion={findSession?.focusVersion ?? 0}
          onQueryChange={handleFindQueryChange}
          onNext={handleFindNext}
          onPrevious={handleFindPrevious}
          onClose={closeFind}
          autoFocus
        />
      )}

      {/* Plan content */}
      <div className="task-approval-content">
        <div className="viewer-markdown">{renderPlanMarkdown}</div>
      </div>

      {hasUnsentNotes && (
        <div className="task-approval-feedback-cue" role="status">
          You have {noteCountLabel} of unsent feedback. Send feedback, or approve
          without sending those notes.
        </div>
      )}

      {contextUsagePercent && contextRecommendation && (
        <div className={`task-approval-context-cue task-approval-context-cue--${contextRecommendation.kind}`}>
          <span className="task-approval-context-cue__label">Context</span>
          <span className="task-approval-context-cue__value">{contextUsagePercent} used</span>
          <span className="task-approval-context-cue__recommendation">
            {contextRecommendation.label}
          </span>
          <span className="task-approval-context-cue__hint">
            Continue keeps this discussion; Compact and continue starts fresh from a summary. Both stay in this workspace.
          </span>
        </div>
      )}

      {approvalError && (
        <div className="task-approval-error" role="alert">
          {approvalError}
        </div>
      )}

      {/* Action toolbar */}
      <div className="task-approval-actions">
        <button
          className={[
            'task-approval-btn',
            'task-approval-btn--feedback',
            hasUnsentNotes && 'task-approval-btn--recommended',
          ]
            .filter(Boolean)
            .join(' ')}
          onClick={handleSendFeedback}
          disabled={!mutationEnabled || !hasUnsentNotes}
          aria-label={`Request changes (${notes.length})`}
          title={
            !hasUnsentNotes
              ? 'Add annotations to the plan before sending feedback'
              : `Send ${noteCountLabel} as feedback`
          }
        >
          <Send size={18} />
          <span className="task-approval-btn-label-full">Request changes ({notes.length})</span>
          <span className="task-approval-btn-label-compact">Revise</span>
        </button>
        <button
          className={[
            'task-approval-btn',
            'task-approval-btn--approve',
            hasUnsentNotes && 'task-approval-btn--subdued',
            !hasUnsentNotes && contextRecommendation?.kind === 'continue-here' && 'task-approval-btn--recommended-decision',
          ]
            .filter(Boolean)
            .join(' ')}
          disabled={!mutationEnabled || approvingHandoff !== null}
          onClick={() => handleApprove('continue_in_current_conversation')}
          aria-label="Continue"
        >
          {approvingHandoff === 'continue_in_current_conversation' ? (
            <>
              <Loader2 size={18} className="spinning" />
              Approving...
            </>
          ) : (
            <>
              <Check size={18} />
              <span className="task-approval-btn-label-full">Continue</span>
              <span className="task-approval-btn-label-compact">Continue</span>
            </>
          )}
        </button>
        <button
          className={[
            'task-approval-btn',
            'task-approval-btn--approve',
            hasUnsentNotes && 'task-approval-btn--subdued',
            !hasUnsentNotes && contextRecommendation?.kind === 'compact' && 'task-approval-btn--recommended-decision',
          ]
            .filter(Boolean)
            .join(' ')}
          disabled={!mutationEnabled || approvingHandoff !== null}
          onClick={() => handleApprove('compact_and_continue')}
          aria-label="Compact and continue"
        >
          {approvingHandoff === 'compact_and_continue' ? (
            <>
              <Loader2 size={18} className="spinning" />
              Approving...
            </>
          ) : (
            <>
              <Check size={18} />
              <span className="task-approval-btn-label-full">Compact and continue</span>
              <span className="task-approval-btn-label-compact">Compact and continue</span>
            </>
          )}
        </button>
      </div>

      {/* Annotation Dialog */}
      {annotatingLine && (
        <div
          className="task-approval-annotation-overlay"
          onPointerDown={(event) => {
            annotationBackdropPressed.current = event.target === event.currentTarget;
          }}
          onPointerCancel={() => {
            annotationBackdropPressed.current = false;
          }}
          onClick={(event) => {
            // Releasing the opening long press can click the new backdrop.
            if (event.target === event.currentTarget && annotationBackdropPressed.current) {
              setAnnotatingLine(null);
            }
            annotationBackdropPressed.current = false;
          }}
        >
          <div
            className="task-approval-annotation-dialog"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="task-approval-annotation-header">
              <span>Line {annotatingLine.lineNumber}</span>
              <button onClick={() => setAnnotatingLine(null)}>
                <X size={18} />
              </button>
            </div>
            <div className="task-approval-annotation-preview">
              {safePrefix(annotatingLine.lineContent, 100)}
              {annotatingLine.lineContent.length > 100 && '...'}
            </div>
            <textarea
              ref={noteInputRef}
              className="task-approval-annotation-input"
              placeholder="Add your note..."
              value={noteInput}
              onChange={(e) => setNoteInput(e.target.value)}
              rows={3}
            />
            <div className="task-approval-annotation-actions">
              <button onClick={() => setAnnotatingLine(null)}>Cancel</button>
              <button
                className="primary"
                onClick={handleAddNote}
                disabled={!noteInput.trim()}
              >
                Add Note
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Notes Panel */}
      {showNotesPanel && (
        <div className="task-approval-notes-panel">
          <div className="task-approval-notes-header">
            <span>Notes ({notes.length})</span>
            <button onClick={() => setShowNotesPanel(false)}>
              <ChevronDown size={18} />
            </button>
          </div>
          <div className="task-approval-notes-list">
            {notes.map((note) => (
              <div key={note.id} className="task-approval-note">
                <div className="task-approval-note-header">
                  <button
                    className="task-approval-note-line"
                    onClick={() => handleJumpToLine(note.lineNumber)}
                  >
                    Line {note.lineNumber}
                  </button>
                  <button
                    className="task-approval-note-delete"
                    onClick={() => handleDeleteNote(note.id)}
                  >
                    <Trash2 size={14} />
                  </button>
                </div>
                <div className="task-approval-note-preview">
                  {safePrefix(note.lineContent, 60)}
                  {note.lineContent.length > 60 && '...'}
                </div>
                <div className="task-approval-note-text">{note.note}</div>
              </div>
            ))}
          </div>
          <div className="task-approval-notes-actions">
            <button onClick={handleClearAll}>Clear All</button>
            <button className="primary" onClick={handleSendFeedback}>
              <Send size={16} />
              Send All
            </button>
          </div>
        </div>
      )}

      {/* Discard Confirmation */}
      {discardConfirmOpen && (
        <div className="task-approval-confirm-overlay">
          <div
            className="task-approval-confirm-dialog"
            onClick={(e) => e.stopPropagation()}
          >
            <p>
              Discard this task? The agent will be informed the task was
              rejected.
            </p>
            <div className="task-approval-confirm-actions">
              <button onClick={() => setDiscardConfirmOpen(false)}>
                Cancel
              </button>
              <button className="danger" onClick={confirmDiscard}>
                Discard
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
