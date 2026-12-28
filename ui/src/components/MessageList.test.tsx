import { MemoryRouter } from 'react-router-dom';
import '../index.css';
import { readFileSync } from 'node:fs';
import { createRef, forwardRef, StrictMode, useEffect, useImperativeHandle, useLayoutEffect, useRef } from 'react';
import { FocusScopeProvider, useFocusScopeCommands } from '../hooks/useFocusScope';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { render, waitFor, act, fireEvent, screen } from '@testing-library/react';
import { GESTURE_STALE_MS } from './VirtualTranscript';
import type { VirtualTranscriptPhysicalSnapshot, VirtualTranscriptRangeChange, VirtualTranscriptPositioningAuthority } from './VirtualTranscript';
import type { ConversationState, Message } from '../api';
import type { AgentTextHighlight, AgentTextRevealRequest } from './MessageComponents';
import { MessageList } from './MessageList';
import * as scrollPolicy from '../conversation/scrollMachine';
import type { HistoryScrollCommand } from '../conversation/historyExpansion';
import { transcriptPositioningCommandKey, type TranscriptPositioningInput } from '../conversation/transcriptPositioning';
import { ConversationContext } from '../conversation/ConversationContext';
import { ConversationStore } from '../conversation/ConversationStore';
import { buildReadFileOutputProjection } from './viewer-find/searchProjections';

// MessageList now subscribes to the conversation store for
// useStreamingStartedAt (session-stable key). Wrap renders in a
// minimal context — no driver, no polling — sufficient for the
// selector to short-circuit on absent atoms.
function withConvContext(ui: React.ReactElement): React.ReactElement {
  const store = new ConversationStore();
  return (
    <ConversationContext.Provider value={store}>
      <MemoryRouter><FocusScopeProvider>{ui}</FocusScopeProvider></MemoryRouter>
    </ConversationContext.Provider>
  );
}

function PushScopeOnMount({ scopeId, children }: { scopeId: string; children: React.ReactNode }) {
  const { pushScope, popScope } = useFocusScopeCommands();
  useLayoutEffect(() => {
    pushScope(scopeId);
    return () => popScope(scopeId);
  }, [popScope, pushScope, scopeId]);
  return <>{children}</>;
}

// Render counter for the AgentMessage mock. The mock is memo()d like the
// real component, so this counts actual re-renders — the render-unit
// identity regression test (task 58044) asserts state ticks don't bump it.
const agentRenderCounter = vi.hoisted(() => ({ count: 0 }));
const agentMessageMockState = vi.hoisted(() => ({ autoHandleReveal: true }));
const agentMessageProps = vi.hoisted(
  () => [] as Array<{
    message: Message;
    forceExpandedText: boolean | undefined;
    isLatestAgentMessage: boolean | undefined;
    revealRequest?: AgentTextRevealRequest | null;
    activeHighlight?: AgentTextHighlight | null;
  }>,
);

vi.mock('./MessageComponents', async () => {
  const React = await import('react');
  return {
    UserMessage: ({ message }: { message: { sequence_id: number } }) => (
      <div className="message user" data-sequence-id={message.sequence_id} data-payload-kind="user">user</div>
    ),
    QueuedUserMessage: () => (
      <div className="message queued" data-payload-kind="pending">pending</div>
    ),
    AgentMessage: React.memo(({ message, forceExpandedText, isLatestAgentMessage, revealRequest, activeHighlight, onRevealHandled }: { message: Message; forceExpandedText?: boolean; isLatestAgentMessage?: boolean; revealRequest?: AgentTextRevealRequest | null; activeHighlight?: AgentTextHighlight | null; onRevealHandled?: ((request: AgentTextRevealRequest) => void) | undefined }) => {
      agentRenderCounter.count++;
      agentMessageProps.push({
        message,
        forceExpandedText,
        isLatestAgentMessage,
        ...(revealRequest !== undefined ? { revealRequest } : {}),
        ...(activeHighlight !== undefined ? { activeHighlight } : {}),
      });
      React.useEffect(() => {
        if (agentMessageMockState.autoHandleReveal && revealRequest && onRevealHandled) onRevealHandled(revealRequest);
      }, [revealRequest, onRevealHandled]);
      return <div className="message agent" data-sequence-id={message.sequence_id} data-highlight-fragment={activeHighlight?.fragmentId ?? ''}>agent</div>;
    }),
    ToolOnlyAgentTurnGroup: ({ members, revealRequest, activeHighlight, onRevealHandled }: {
      members: Array<{ agent: Message }>;
      revealRequest?: AgentTextRevealRequest | null;
      activeHighlight?: AgentTextHighlight | null;
      onRevealHandled?: ((request: AgentTextRevealRequest) => void) | undefined;
    }) => {
      React.useEffect(() => {
        if (agentMessageMockState.autoHandleReveal && revealRequest && onRevealHandled) onRevealHandled(revealRequest);
      }, [revealRequest, onRevealHandled]);
      return <>
        {members.map(({ agent }) => {
          agentRenderCounter.count++;
          agentMessageProps.push({ message: agent, forceExpandedText: false, isLatestAgentMessage: false, ...(revealRequest !== undefined ? { revealRequest } : {}), ...(activeHighlight !== undefined ? { activeHighlight } : {}) });
          return <div key={agent.message_id} id={`message-${agent.message_id}`} className="message agent" data-sequence-id={agent.sequence_id}>agent</div>;
        })}
      </>;
    },
    SubAgentStatus: ({ stateData }: { stateData: { pending: Array<{ task: string }>; completed_results: Array<{ task: string }> } }) => (
      <div data-testid="subagent-status-mock">
        {stateData.completed_results.map((agent, index) => <div key={`completed-${index}`}>{`completed ${agent.task}`}</div>)}
        {stateData.pending.map((agent, index) => <div key={`pending-${index}`}>{`pending ${agent.task}`}</div>)}
      </div>
    ),
    SkillCommandText: ({ text }: { text: string }) => {
      const [token = '', ...rest] = text.split(/\s+/);
      return (
        <span className="skill-command-inline">
          <span className="skill-command-chip"><span className="skill-command-slash">/</span><span className="skill-command-name">{token.replace(/^\//, '')}</span></span>
          {rest.length > 0 && <span className="skill-command-args"> {rest.join(' ')}</span>}
        </span>
      );
    },
    renderHighlightedText: (text: string, start: number, end: number) => (
      <>{text.slice(0, start)}<mark className="viewer-find-inline-match viewer-find-inline-match--active">{text.slice(start, end)}</mark>{text.slice(end)}</>
    ),
    formatMessageTime: () => '12:00',
  };
});

vi.mock('./StreamingMessage', () => ({
  StreamingMessage: () => null,
}));

vi.mock('./MessageContextMenu', () => ({
  MessageContextMenu: () => null,
}));

// Mock VirtualTranscript as a passthrough that renders all items plus the
// header. Real virtualization is covered by VirtualTranscript tests and render
// fixtures. Unit tests focus on:
//   - render-unit construction (buildRenderUnits)
//   - per-unit component dispatch
//   - keyed in-place reconciliation across the pending → sent transition
//
// The mock captures `onTotalExtentChange` and shares scroll command mocks so
// tests can exercise the manual auto-follow callback (see the
// `handleTotalListHeightChanged` test group).
const virtualTranscriptMock = {
  rebindScroller: undefined as ((element: HTMLDivElement | null) => void) | undefined,
  churnDuringLayout: false,
  scrollToIndex: vi.fn(),
  scrollToOwnedIndex: vi.fn(),
  completePosition: vi.fn(),
  interruptPosition: vi.fn(),
  cancelPosition: vi.fn(),
  scrollToTail: vi.fn(),
  setTailFollowAllowed: vi.fn(),
  isProgrammaticScroll: vi.fn(),
  captureVisibleAnchor: vi.fn(),
  preserveViewportOnNextItemsChange: vi.fn(),
  measureOffsetForIndex: vi.fn(),
  measureOffsetForIndexAtSnapshot: vi.fn(),
  layoutRevision: vi.fn(),
  physicalSnapshot: vi.fn(),
  totalExtentChanged: null as ((height: number) => void) | null,
  pinnedChanged: null as ((pinned: boolean) => void) | null,
  rangeChanged: null as ((snapshot: VirtualTranscriptRangeChange) => void) | null,
  publishDuringLayout: false,
  positioningAuthority: { kind: 'absent' } as VirtualTranscriptPositioningAuthority,
  currentSnapshot: { renderedRange: null, visibleRange: null, viewportTop: 0, layoutRevision: 1, targetMeasured: false } as VirtualTranscriptPhysicalSnapshot,
  renderedIndices: null as Set<number> | null,
};

function indexOrZero(index: number): number {
  return index;
}

beforeEach(() => {
  virtualTranscriptMock.scrollToIndex = vi.fn();
  virtualTranscriptMock.scrollToOwnedIndex = vi.fn((_owner: string, ...args: unknown[]) => virtualTranscriptMock.scrollToIndex(...args));
  virtualTranscriptMock.cancelPosition = vi.fn();
  virtualTranscriptMock.scrollToTail = vi.fn();
  virtualTranscriptMock.setTailFollowAllowed = vi.fn();
  virtualTranscriptMock.isProgrammaticScroll = vi.fn(() => false);
  virtualTranscriptMock.completePosition = vi.fn();
  virtualTranscriptMock.interruptPosition = vi.fn();
  virtualTranscriptMock.captureVisibleAnchor = vi.fn(() => null);
  virtualTranscriptMock.preserveViewportOnNextItemsChange = vi.fn();
  virtualTranscriptMock.measureOffsetForIndex = vi.fn(() => null);
  virtualTranscriptMock.measureOffsetForIndexAtSnapshot = vi.fn((index: number, snapshot: VirtualTranscriptPhysicalSnapshot) => snapshot.targetIndex === index ? snapshot.targetOffset ?? null : null);
  virtualTranscriptMock.layoutRevision = vi.fn(() => 1);
  virtualTranscriptMock.currentSnapshot = { renderedRange: null, visibleRange: null, viewportTop: 0, layoutRevision: 1, targetMeasured: false };
  virtualTranscriptMock.physicalSnapshot = vi.fn((targetIndex?: number) => targetIndex === undefined
    ? virtualTranscriptMock.currentSnapshot
    : { ...virtualTranscriptMock.currentSnapshot, targetIndex, targetOffset: virtualTranscriptMock.measureOffsetForIndex(indexOrZero(targetIndex)), targetMeasured: true });
  virtualTranscriptMock.totalExtentChanged = null;
  virtualTranscriptMock.pinnedChanged = null;
  virtualTranscriptMock.rangeChanged = null;
  virtualTranscriptMock.publishDuringLayout = false;
  virtualTranscriptMock.positioningAuthority = { kind: 'absent' };
  virtualTranscriptMock.renderedIndices = null;
  agentRenderCounter.count = 0;
  agentMessageProps.length = 0;
  agentMessageMockState.autoHandleReveal = true;
});

vi.mock('./VirtualTranscript', async () => {
  const actual = await vi.importActual<typeof import('./VirtualTranscript')>('./VirtualTranscript');
  return {
    ...actual,
    VirtualTranscript: forwardRef(<T,>({
      items,
      renderItem,
      getKey,
      scrollerRef,
      scrollerId,
      onTotalExtentChange,
      onPinnedChange,
      onRangeChange,
      header,
      positioningAuthority,
      empty,
    }: {
      items: readonly T[];
      renderItem: (item: T, index: number) => React.ReactNode;
      getKey?: (item: T, index: number) => React.Key;
      scrollerRef?: (ref: HTMLDivElement | null) => void;
      scrollerId?: string;
      onTotalExtentChange?: (height: number) => void;
      onPinnedChange?: (pinned: boolean) => void;
      onRangeChange?: (snapshot: VirtualTranscriptRangeChange) => void;
      positioningAuthority?: VirtualTranscriptPositioningAuthority;
      header?: React.ReactNode;
      empty?: React.ReactNode;
    }, ref: React.Ref<{ scrollToIndex: (index: number, align: 'start' | 'end', viewportStartOffset?: number) => void; scrollToTail: () => void; setTailFollowAllowed: (allowed: boolean) => void; isProgrammaticScroll: (scrollTop: number) => boolean; captureVisibleAnchor: () => unknown; preserveViewportOnNextItemsChange: () => void; measureOffsetForIndex: (index: number) => number | null; measureOffsetForIndexAtSnapshot: (index: number, snapshot: VirtualTranscriptPhysicalSnapshot) => number | null; layoutRevision: () => number; physicalSnapshot: (targetIndex?: number) => VirtualTranscriptPhysicalSnapshot }>) => {
      const containerRef = useRef<HTMLDivElement>(null);
      virtualTranscriptMock.positioningAuthority = positioningAuthority ?? { kind: 'absent' };
      if (onTotalExtentChange) {
        virtualTranscriptMock.totalExtentChanged = onTotalExtentChange;
      }
      if (onPinnedChange) {
        virtualTranscriptMock.pinnedChanged = onPinnedChange;
      }
      if (onRangeChange) {
        virtualTranscriptMock.rangeChanged = (snapshot) => {
          virtualTranscriptMock.currentSnapshot = snapshot;
          onRangeChange(snapshot);
        };
      }
      useImperativeHandle(ref, () => ({
        scrollToIndex: virtualTranscriptMock.scrollToIndex,
        scrollToOwnedIndex: virtualTranscriptMock.scrollToOwnedIndex,
        completePosition: virtualTranscriptMock.completePosition,
        interruptPosition: virtualTranscriptMock.interruptPosition,
        cancelPosition: virtualTranscriptMock.cancelPosition,
        scrollToTail: virtualTranscriptMock.scrollToTail,
        setTailFollowAllowed: virtualTranscriptMock.setTailFollowAllowed,
        isProgrammaticScroll: virtualTranscriptMock.isProgrammaticScroll,
        captureVisibleAnchor: virtualTranscriptMock.captureVisibleAnchor,
        preserveViewportOnNextItemsChange: virtualTranscriptMock.preserveViewportOnNextItemsChange,
        measureOffsetForIndex: virtualTranscriptMock.measureOffsetForIndex,
        measureOffsetForIndexAtSnapshot: virtualTranscriptMock.measureOffsetForIndexAtSnapshot,
        layoutRevision: virtualTranscriptMock.layoutRevision,
        physicalSnapshot: virtualTranscriptMock.physicalSnapshot,
      }), []);
      useLayoutEffect(() => {
        if (virtualTranscriptMock.publishDuringLayout) {
          virtualTranscriptMock.publishDuringLayout = false;
          onRangeChange?.(virtualTranscriptMock.currentSnapshot);
        }
      });
      virtualTranscriptMock.rebindScroller = scrollerRef;
      useLayoutEffect(() => {
        if (virtualTranscriptMock.churnDuringLayout) {
          scrollerRef?.(null);
          scrollerRef?.(containerRef.current);
        }
      });
      useLayoutEffect(() => {
        scrollerRef?.(containerRef.current);
        return () => scrollerRef?.(null);
      }, [scrollerRef]);
      return (
        <div
          data-testid="mock-virtual-transcript"
          id={scrollerId}
          ref={containerRef}
          tabIndex={0}
          style={{ overflowY: 'auto', height: '100%' }}
        >
          {header}
          {items.length === 0 ? empty : items.map((item, i) => {
            if (virtualTranscriptMock.renderedIndices && !virtualTranscriptMock.renderedIndices.has(i)) return null;
            const key = getKey ? getKey(item, i) : i;
            return <div key={key}>{renderItem(item, i)}</div>;
          })}
        </div>
      );
    }),
  };
});

function makeMessage(sequence_id: number, message_type: Message['message_type'] = 'user'): Message {
  const content = message_type === 'tool'
    ? { tool_use_id: `tool-${sequence_id}`, content: 'tool result', is_error: false }
    : { text: `message ${sequence_id}` };
  return {
    event_presentation: null,
    message_id: `msg-${sequence_id}`,
    sequence_id,
    message_type,
    conversation_id: 'conv-under-test',
    content,
    created_at: '2024-01-01T00:00:00Z',
  } as Message;
}

const appCss = readFileSync(`${process.cwd()}/src/index.css`, 'utf8');

const idleState: ConversationState = { type: 'idle' };

function makeRestoreAfterPrefixExpansionCommand(overrides: Partial<Extract<HistoryScrollCommand, { kind: 'restore_after_prefix_expansion' }>> = {}): Extract<HistoryScrollCommand, { kind: 'restore_after_prefix_expansion' }> {
  return {
    kind: 'restore_after_prefix_expansion',
    token: 1,
    requestToken: 11,
    view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 },
    messageId: 'msg-2',
    viewportStartOffset: -24,
    ...overrides,
  };
}


function transcriptPositioningForCommand(command?: HistoryScrollCommand | null): TranscriptPositioningInput {
  return command
    ? { kind: 'positioning', command }
    : { kind: 'idle', view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } };
}

const flushMicrotasks = async () => {
  await act(async () => {
    await Promise.resolve();
  });
};

function makeJumpToMessageCommand(overrides: Partial<Extract<HistoryScrollCommand, { kind: 'jump_to_message' }>> = {}): Extract<HistoryScrollCommand, { kind: 'jump_to_message' }> {
  return {
    kind: 'jump_to_message',
    token: 1,
    requestToken: 11,
    view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 },
    targetMessageId: 'msg-2',
    ...overrides,
  };
}

describe('latest assistant expansion in compact mode', () => {
  it('shows the latest finalized assistant text fully in compact mode', () => {
    const messages: Message[] = [
      { ...makeMessage(1, 'user'), message_id: 'user-1', content: { text: 'Please summarize the plan.' } },
      { ...makeMessage(2, 'agent'), message_id: 'agent-1', content: [{ type: 'text', text: 'Older assistant summary that should collapse in compact mode.\n\nSecond line.' }] },
      { ...makeMessage(3, 'user'), message_id: 'user-2', content: { text: 'Anything else?' } },
      { ...makeMessage(4, 'agent'), message_id: 'agent-2', content: [{ type: 'text', text: 'Latest assistant summary should stay expanded in compact mode.\n\nSecond line.' }] },
    ];

    render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-latest-expanded"
          slug="conv-latest-expanded"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    expect(agentMessageProps).toHaveLength(2);
    expect(agentMessageProps[0]?.forceExpandedText).toBe(false);
    expect(agentMessageProps[1]?.forceExpandedText).toBe(true);
    expect(agentMessageProps[0]?.isLatestAgentMessage).toBe(false);
    expect(agentMessageProps[1]?.isLatestAgentMessage).toBe(true);
  });
});

describe('MessageList', () => {
  it('claims find only while open, refocuses on repeat, and closes from transcript body', async () => {
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1)]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-find"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    const transcript = screen.getByTestId('mock-virtual-transcript');
    expect(transcript).toHaveAttribute('id', 'messages');
    transcript.focus();
    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
    expect(input).toHaveFocus();

    transcript.focus();
    expect(transcript).toHaveFocus();
    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    await waitFor(() => expect(input).toHaveFocus());

    transcript.focus();
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('textbox', { name: 'Find in viewer' })).toBeNull();
    await waitFor(() => expect(transcript).toHaveFocus());

    const escape = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    window.dispatchEvent(escape);
    expect(escape.defaultPrevented).toBe(false);
  });

  it('falls back to the live transcript when the find focus origin was virtualized away', async () => {
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1)]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-find-detached"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-detached', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    const transcript = screen.getByTestId('mock-virtual-transcript');
    const opener = document.createElement('button');
    transcript.appendChild(opener);
    opener.focus();
    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    await screen.findByRole('textbox', { name: 'Find in viewer' });
    opener.remove();
    fireEvent.keyDown(window, { key: 'Escape' });

    await waitFor(() => expect(transcript).toHaveFocus());
  });

  it('clears an unhandled reveal request when the query clears its active match', async () => {
    agentMessageMockState.autoHandleReveal = false;
    const message = { ...makeMessage(1, 'agent'), content: [{ type: 'text', text: 'hidden alpha match' }] } as Message;
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[message]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-find-pending-reveal"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-pending-reveal', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
    fireEvent.change(input, { target: { value: 'alpha' } });
    await waitFor(() => expect(
      [...agentMessageProps].reverse().find((entry) => entry.revealRequest)?.revealRequest,
    ).toBeTruthy());

    fireEvent.change(input, { target: { value: '' } });

    await waitFor(() => expect(agentMessageProps.at(-1)?.revealRequest).toBeUndefined());
    expect(input).toBeInTheDocument();
  });

  it('clears a pending reveal request when navigation moves to a header target', async () => {
    agentMessageMockState.autoHandleReveal = false;
    const message = { ...makeMessage(1, 'agent'), content: [{ type: 'text', text: 'alpha row match' }] } as Message;
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[message]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-find-header-clears-reveal"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-header-clears-reveal', generation: 1, transcriptGeneration: 1 } }}
        systemPrompt="alpha header match"
      />,
    ));

    fireEvent.click(document.querySelector('.system-prompt-header') as HTMLElement);
    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    fireEvent.change(await screen.findByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'alpha' } });
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    await waitFor(() => expect([...agentMessageProps].reverse().find((entry) => entry.revealRequest)?.revealRequest).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'Next' }));

    await waitFor(() => expect(agentMessageProps.at(-1)?.revealRequest).toBeUndefined());
    expect(document.querySelector('.system-prompt-content')).toHaveClass('viewer-find-row-match--active');
  });

  it('steps from the normalized transcript match index after results shrink', async () => {
    const initialMessages: Message[] = [
      { ...makeMessage(1, 'agent'), content: [{ type: 'text', text: 'alpha one' }] },
      { ...makeMessage(2, 'agent'), content: [{ type: 'text', text: 'alpha two' }] },
      { ...makeMessage(3, 'agent'), content: [{ type: 'text', text: 'alpha three' }] },
    ];
    const { rerender } = render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={initialMessages}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-find-normalized"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-normalized', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
    fireEvent.change(input, { target: { value: 'alpha' } });
    expect(screen.getByText('1 of 3')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(screen.getByText('3 of 3')).toBeInTheDocument();

    rerender(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={initialMessages.slice(0, 2)}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-find-normalized"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-normalized', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));
    expect(screen.getByText('2 of 2')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(screen.getByText('1 of 2')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Previous' }));
    expect(screen.getByText('2 of 2')).toBeInTheDocument();
  });

  it('searches expanded system prompt text when visible in the transcript header', async () => {
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1)]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-system-prompt-find"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-system-prompt-find', generation: 1, transcriptGeneration: 1 } }}
        systemPrompt="alpha directive\nsecond line"
      />,
    ));

    fireEvent.click(document.querySelector('.system-prompt-header') as HTMLElement);
    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
    fireEvent.change(input, { target: { value: 'alpha directive' } });

    expect(screen.getByText('1 of 1')).toBeInTheDocument();
  });

  it('reveals and highlights the expanded system prompt header match instead of scrolling to a row', async () => {
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1)]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-system-prompt-target"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-system-prompt-target', generation: 1, transcriptGeneration: 1 } }}
        systemPrompt="alpha directive\nsecond line"
      />,
    ));

    fireEvent.click(document.querySelector('.system-prompt-header') as HTMLElement);
    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
    fireEvent.change(input, { target: { value: 'alpha directive' } });

    const header = document.querySelector('.system-prompt-content') as HTMLElement;
    await waitFor(() => expect(header).toHaveClass('viewer-find-row-match--active'));
    expect(header).toHaveAttribute('data-fragment-id', 'system-prompt-text');
    expect(header.querySelector('.viewer-find-inline-match--active')).toHaveTextContent('alpha directive');
  });

  it('does not re-scroll the active transcript match on unrelated streaming-buffer ticks', async () => {
    const store = new ConversationStore();
    const messages = [
      { ...makeMessage(1, 'agent'), content: [{ type: 'text', text: 'alpha earlier match' }] },
      { ...makeMessage(2, 'user'), content: { text: 'later row' } },
    ] as Message[];

    render(
      <ConversationContext.Provider value={store}>
        <FocusScopeProvider>
          <MessageList
            streamingRequestId={null}
            slug="conv-stream-find"
            messages={messages}
            pendingMessages={[]}
            convState={idleState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-stream-find"
            transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-stream-find', generation: 1, transcriptGeneration: 1 } }}
          />
        </FocusScopeProvider>
      </ConversationContext.Provider>,
    );

    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
    fireEvent.change(input, { target: { value: 'alpha' } });

    await waitFor(() => expect(screen.getByText('1 of 1')).toBeInTheDocument());

    const activeRow = document.querySelector('[data-render-unit-key="msg-1"]') as HTMLElement;
    expect(activeRow).not.toBeNull();
    activeRow.scrollIntoView = vi.fn();

    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(screen.getByText('1 of 1')).toBeInTheDocument();
    activeRow.scrollIntoView = vi.fn();

    act(() => {
      store.dispatch('conv-stream-find', {
        type: 'sse_token',
        sequenceId: 99,
        requestId: 'req-1',
        delta: 'token',
      });
    });

    expect(activeRow.scrollIntoView).not.toHaveBeenCalled();
    expect(screen.getByText('1 of 1')).toBeInTheDocument();
  });

  it('does not build transcript matches while find is closed or queryless', async () => {
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1)]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-lazy-find"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-lazy-find', generation: 1, transcriptGeneration: 1 } }}
        systemPrompt="alpha directive"
      />,
    ));

    fireEvent.click(document.querySelector('.system-prompt-header') as HTMLElement);
    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    expect(screen.getByRole('textbox', { name: 'Find in viewer' })).toHaveValue('');
    fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'alpha' } });
    expect(screen.getByText('1 of 1')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    await waitFor(() => expect(screen.queryByRole('textbox', { name: 'Find in viewer' })).toBeNull());
  });

  it('renders overlay scope without opening transcript find shortcuts', () => {
    render(withConvContext(
      <PushScopeOnMount scopeId="overlay-scope">
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1)]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-escape-scope"
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-escape-scope', generation: 1, transcriptGeneration: 1 } }}
        />
      </PushScopeOnMount>,
    ));

    fireEvent.keyDown(window, { key: 'f', metaKey: true });
    expect(screen.queryByRole('textbox', { name: 'Find in viewer' })).toBeNull();
  });

  it('renders skill rows using the same visible trigger, source, and snippet fields users see', () => {
    const skillMessage = {
      ...makeMessage(7, 'skill'),
      content: {
        name: 'dogfood',
        trigger: '/dogfood alpha --trace',
        args: 'alpha --trace',
        source: '/skills/dogfood/SKILL.md',
        snippet: 'Alpha walkthrough',
      },
    } as unknown as Message;

    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[skillMessage]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-skill-find"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-skill-find', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    expect(screen.getByText('dogfood')).toBeInTheDocument();
    expect(screen.getByText('alpha --trace')).toBeInTheDocument();
  });

  it('renders sub-agent rows in completed-then-pending order', () => {
    const awaitingState: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [{ agent_id: 'p1', task: 'shared alpha pending' }],
      completed_results: [{ agent_id: 'c1', task: 'shared alpha completed', outcome: { type: 'success', result: 'done' } }],
    } as ConversationState;

    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[]}
        pendingMessages={[]}
        convState={awaitingState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-subagent-find"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-subagent-find', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    const text = screen.getByTestId('subagent-status-mock').textContent;
    expect(text?.indexOf('completed shared alpha completed')).toBeLessThan(text?.indexOf('pending shared alpha pending') ?? -1);
  });

  it('renders skill invocations as inline slash-command user messages with attachments', () => {
    const skillMessage = {
      ...makeMessage(7, 'skill'),
      origin: { kind: 'user_api' },
      content: {
        name: 'dogfood',
        trigger: '/dogfood http://localhost:8042',
        files: [
          {
            original_name: 'notes.txt',
            size_bytes: 512,
            stored_path: '/tmp/notes.txt',
          },
        ],
      },
    } as unknown as Message;

    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[skillMessage]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-skill"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const message = container.querySelector('.message.user[data-sequence-id="7"]');
    expect(message).not.toBeNull();
    expect(message).toHaveTextContent('User · API');
    expect(message).toHaveTextContent('/dogfood http://localhost:8042');
    expect(message).toHaveTextContent('notes.txt');
    expect(message).toHaveTextContent('512 B');
    expect(message?.querySelector('.skill-command-name')).toHaveTextContent('dogfood');
    expect(message?.querySelector('.skill-command-args')).toHaveTextContent('http://localhost:8042');
    expect(container).not.toHaveTextContent('skill:');
    expect(container.querySelector('.skill-indicator')).toBeNull();
  });

  it('pending → sent acknowledgement keeps a single keyed render unit (REQ-MLRU-001)', async () => {
    // The previous bug class: a pending_user TailUnit was promoted to a
    // user HistoricalUnit on ack, which required scroll compensation
    // (PR #152 hotfix). The new model emits pending_user as a
    // HistoricalUnit appended at the tail of historicalUnits, sharing
    // the eventual user unit's key (localId == message_id at ack). The
    // pending → sent transition is therefore a keyed in-place update
    // on a single DOM node — no cross-region promotion.
    const pending = {
      localId: 'msg-21',
      conversationId: 'conv-1',
      text: 'pending acknowledgement',
      images: [],
      timestamp: 1,
      status: 'pending' as const,
    };
    const historical = Array.from({ length: 20 }, (_, i) => makeMessage(i + 1, 'user'));

    const { container, rerender } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[pending]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-ack"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    await waitFor(() => expect(container.querySelector('[data-render-unit-key="msg-21"]')).not.toBeNull());

    // Capture the wrapper DOM node + its initial payload kind before
    // the ack rerender. Same key + same node identity post-rerender is
    // what proves React reconciled in-place rather than unmount/remount.
    const wrapperBefore = container.querySelector('[data-render-unit-key="msg-21"]');
    expect(wrapperBefore).not.toBeNull();
    expect(wrapperBefore!.querySelector('[data-payload-kind]')?.getAttribute('data-payload-kind')).toBe('pending');

    rerender(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[
            ...historical,
            {
              ...makeMessage(21, 'user'),
              message_id: 'msg-21',
              content: { text: pending.text },
            },
          ]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-ack"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    // The render-unit-key wrapper for `msg-21` survives the ack — same
    // node identity, payload kind swaps pending → user.
    await waitFor(() => {
      const nodes = container.querySelectorAll('[data-render-unit-key="msg-21"]');
      expect(nodes).toHaveLength(1);
      expect(nodes[0]!.querySelector('[data-payload-kind]')?.getAttribute('data-payload-kind')).toBe('user');
    });
    const wrapperAfter = container.querySelector('[data-render-unit-key="msg-21"]');
    expect(wrapperAfter).toBe(wrapperBefore);
  });

  it('folds trailing tool messages into the owning agent_turn unit (REQ-MLRU-002)', () => {
    const historical = [
      ...Array.from({ length: 20 }, (_, i) => makeMessage(i + 1, 'user')),
      makeMessage(21, 'agent'),
      ...Array.from({ length: 20 }, (_, i) => makeMessage(22 + i, 'tool')),
    ];

    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-a"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    // buildRenderUnits consumes trailing tool messages into the owning
    // agent_turn's toolResultsByUseId map; there is exactly one agent
    // row, never standalone tool rows (REQ-MLRU-002).
    expect(container.querySelector('[data-sequence-id="21"]')).not.toBeNull();
    expect(container.querySelectorAll('.message.agent')).toHaveLength(1);
  });

  it('makes the stamped VirtualTranscript scroller the chat route scroll owner', async () => {
    const historical = Array.from({ length: 100 }, (_, i) => makeMessage(i + 1, 'user'));

    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-scroll-owner"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const mainArea = container.querySelector<HTMLElement>('#main-area');
    await waitFor(() => expect(container.querySelector('#messages')).not.toBeNull());
    const messagesScroller = container.querySelector<HTMLElement>('#messages');

    expect(mainArea).not.toBeNull();
    expect(messagesScroller).not.toBeNull();
    expect(messagesScroller).toBe(container.querySelector('[data-testid="mock-virtual-transcript"]'));
    expect(mainArea).toHaveClass('chat-main-area');
    expect(appCss).toMatch(/#main-area\s*{[^}]*overflow:\s*hidden auto;/s);
    expect(appCss).toMatch(/#main-area\.chat-main-area\s*{[^}]*overflow:\s*hidden;/s);
    expect(appCss).toMatch(/\.desktop-main\s*{[^}]*overflow:\s*auto;/s);
    expect(appCss).toMatch(/\.desktop-main:has\(\.chat-main-area\)\s*{[^}]*overflow:\s*hidden;/s);
    expect(getComputedStyle(messagesScroller!).overflowY).toBe('auto');
  });

  it('keeps streaming and finalized markdown tables within the readable message width', () => {
    const chatViewRule = appCss.match(/#chat-view\.view\.active\s*{[^}]*}/s)?.[0];
    const tableFallbackRule = appCss.match(/\.markdown-table-scroll\s*{[^}]*}/s)?.[0];
    const tableBreakoutRule = appCss.match(/(\.message\.agent\s*>\s*\.message-content\s*>\s*\.agent-text-block\s*>\s*\.markdown-table-scroll)\s*{([^}]*)}/s);
    const tableBreakoutTableRule = appCss.match(/\.message\.agent\s*>\s*\.message-content\s*>\s*\.agent-text-block\s*>\s*\.markdown-table-scroll\s*>\s*table\s*{([^}]*)}/s)?.[1];
    const markdownTableRule = appCss.match(/\.agent-text-block\s+\.markdown-table-scroll\s+table\s*{([^}]*)}/s)?.[1];
    const transcriptRule = appCss.match(/\.message-virtual-transcript\s*{[^}]*}/s)?.[0];
    const tableCodeRule = appCss.match(/\.message-content\s+\.agent-text-block\s+:where\(th,\s*td\)\s+code\s*{([^}]*)}/s)?.[1];

    expect(chatViewRule).toMatch(/container-type:\s*inline-size/);
    expect(tableFallbackRule).toMatch(/max-width:\s*100%/);
    expect(tableFallbackRule).toMatch(/overflow-x:\s*auto/);
    expect(tableBreakoutRule).toBeNull();
    expect(tableBreakoutTableRule).toBeUndefined();
    expect(appCss).not.toMatch(/100cqw/);
    expect(markdownTableRule).toMatch(/background:\s*var\(--bg-secondary\)/);
    expect(tableFallbackRule).not.toMatch(/background/);
    expect(tableCodeRule).toMatch(/font-size:\s*inherit/);
    expect(appCss).not.toMatch(/\.conversation-markdown-table-scroll\s*>\s*table/);
    expect(appCss).not.toMatch(/\.conversation-markdown-table-scroll\s+:where\(th,\s*td\)/);
    expect(appCss).not.toMatch(/markdown-table-scroll:has/);
    expect(appCss).not.toMatch(/th:nth-child\(2\):last-child/);
    expect(transcriptRule).not.toMatch(/container-type/);
    expect(transcriptRule).not.toMatch(/overflow-x/);
  });

  it('renders a 100-message conversation without throwing', () => {
    // The deleted spacer-based windowing layer had a separate test that
    // asserted a bounded number of rendered units + presence of spacers.
    // With VirtualTranscript owning virtualization, that's a library concern;
    // here we only assert MessageList builds + dispatches render units
    // for a representative payload size. Real windowing behavior is
    // verified by agent-browser smoke against running Phoenix.
    const historical = Array.from({ length: 100 }, (_, i) => makeMessage(i + 1, 'user'));

    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-100"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    expect(container.querySelectorAll('[data-render-unit-key]').length).toBe(100);
  });

  it('uses one VirtualTranscript-owned position command per chapter jump without delayed DOM correction', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 2 }, (_, i) => makeMessage(i + 1, 'user'));
      const listRef = createRef<React.ElementRef<typeof MessageList>>();
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            ref={listRef}
            messages={historical}
            pendingMessages={[]}
            convState={idleState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-jumps"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      scroller.scrollTop = 100;
      const firstMessage = container.querySelector<HTMLElement>('[data-render-unit-key="msg-1"] .message')!;
      const secondMessage = container.querySelector<HTMLElement>('[data-render-unit-key="msg-2"] .message')!;

      act(() => listRef.current?.scrollToUnitIndex(0));
      expect(virtualTranscriptMock.scrollToIndex).toHaveBeenLastCalledWith(0, 'start');
      expect(firstMessage).toHaveClass('jump-highlight');

      act(() => listRef.current?.scrollToUnitIndex(1));
      expect(virtualTranscriptMock.scrollToIndex).toHaveBeenLastCalledWith(1, 'start');
      expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(2);
      expect(firstMessage).not.toHaveClass('jump-highlight');
      expect(secondMessage).toHaveClass('jump-highlight');

      act(() => vi.advanceTimersByTime(601));
      expect(scroller.scrollTop).toBe(100);
      expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('uses only the admitted command and pulses the exact source tool when its disclosure mounts', async () => {
    const source = { ...makeMessage(1, 'agent'), content: [{ type: 'text', text: 'Sending' }, { type: 'tool_use', id: 'source-tool', name: 'send_conversation_message', input: { message: 'payload' } }] } as Message;
    const view = { conversationId: 'aggregate-owner', generation: 1, transcriptGeneration: 1 };
    render(withConvContext(<MessageList streamingRequestId={null} messages={[source]} pendingMessages={[]} convState={idleState} onRetry={vi.fn()} onOpenFile={undefined} conversationId="aggregate-owner" transcriptPositioning={{ kind: 'positioning', command: { kind: 'jump_to_message', token: 1, requestToken: 1, view, targetMessageId: source.message_id } }} sourceCallTarget={{ messageId: source.message_id, toolUseId: 'source-tool' }} />));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(1);
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledWith(0, 'start', undefined, '[data-tool-id="source-tool"]');
    const tool = document.createElement('div');
    tool.dataset['toolId'] = 'source-tool';
    document.querySelector('[data-render-unit-key="msg-1"]')!.append(tool);
    await waitFor(() => expect(tool).toHaveClass('jump-highlight'));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(1);
  });

  it('positions an admitted source call even when ordinary history positioning is idle', () => {
    const source = { ...makeMessage(1, 'agent'), content: [{ type: 'text', text: 'Sending' }, { type: 'tool_use', id: 'source-tool', name: 'send_conversation_message', input: { message: 'payload' } }] } as Message;
    render(withConvContext(<MessageList streamingRequestId={null} messages={[source]} pendingMessages={[]} convState={idleState} onRetry={vi.fn()} onOpenFile={undefined} conversationId="source-member" transcriptPositioning={{ kind: 'idle', view: { conversationId: 'source-member', generation: 1, transcriptGeneration: 1 } }} sourceCallTarget={{ messageId: source.message_id, toolUseId: 'source-tool' }} />));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledWith(0, 'start', 0, '[data-tool-id="source-tool"]');
  });

  it('highlights the exact grouped member targeted by message id', () => {
    const listRef = createRef<React.ElementRef<typeof MessageList>>();
    const first = { ...makeMessage(1, 'agent'), content: [{ type: 'tool_use', id: 'group-use-1', name: 'read_file', input: { path: 'one' } }] } as Message;
    const second = { ...makeMessage(2, 'agent'), content: [{ type: 'tool_use', id: 'group-use-2', name: 'search', input: { pattern: 'two' } }] } as Message;
    const { container } = render(withConvContext(
      <MessageList
        streamingRequestId={null}
        ref={listRef}
        messages={[first, second]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-group-jump"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    expect(listRef.current?.scrollToMessageId(second.message_id)).toBe(true);
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenLastCalledWith(
      0,
      'start',
      0,
      `#message-${second.message_id}, [data-message-id="${second.message_id}"]`,
    );
    expect(container.querySelector(`#message-${second.message_id}`)).toHaveClass('jump-highlight');
    expect(container.querySelector(`#message-${first.message_id}`)).not.toHaveClass('jump-highlight');
  });

  it('highlights only the newest pending jump when virtualized rows mount late', () => {
    const historical = Array.from({ length: 3 }, (_, i) => makeMessage(i + 1, 'user'));
    const listRef = createRef<React.ElementRef<typeof MessageList>>();
    virtualTranscriptMock.renderedIndices = new Set([0]);
    const renderList = () => withConvContext(
      <MessageList
        streamingRequestId={null}
        ref={listRef}
        messages={historical}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-delayed-jumps"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
    );
    const { container, rerender } = render(renderList());
    const scroller = container.querySelector<HTMLElement>('#messages')!;
    scroller.scrollTop = 100;

    act(() => listRef.current?.scrollToUnitIndex(1));
    act(() => listRef.current?.scrollToUnitIndex(2));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(2);

    virtualTranscriptMock.renderedIndices = new Set([0, 1]);
    rerender(renderList());
    expect(container.querySelector('[data-render-unit-key="msg-2"] .message')).not.toHaveClass('jump-highlight');

    virtualTranscriptMock.renderedIndices = new Set([0, 1, 2]);
    rerender(renderList());
    expect(container.querySelector('[data-render-unit-key="msg-2"] .message')).not.toHaveClass('jump-highlight');
    expect(container.querySelector('[data-render-unit-key="msg-3"] .message')).toHaveClass('jump-highlight');
    expect(scroller.scrollTop).toBe(100);
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(2);
  });

  it('keeps terminal probe ownership at issuance when a selected segment changes before finish', () => {
    const message = makeMessage(1, 'user');
    const view = { conversationId: 'probe-product', generation: 2, transcriptGeneration: 3 };
    const command: HistoryScrollCommand = { kind: 'jump_to_message', token: 4, requestToken: 0, view, targetMessageId: message.message_id };
    let probe: import('../hooks/conversationViewAnchorProbe').ViewAnchorProbe | null = null;
    const register = (next: typeof probe) => { probe = next; };
    virtualTranscriptMock.currentSnapshot = { renderedRange: null, visibleRange: null, viewportTop: 0, layoutRevision: 1, targetMeasured: false };
    const list = (scope: string) => withConvContext(<MessageList
      streamingRequestId={null} messages={[message]} pendingMessages={[]} convState={idleState}
      onRetry={vi.fn()} onOpenFile={undefined} conversationId="probe-product"
      transcriptPositioning={{ kind: 'positioning', command }}
      viewAnchorIntent={{ scope, command }} onViewAnchorProbe={register}
    />);
    const { rerender } = render(list('original-segment'));
    expect(probe!()).toEqual({ kind: 'pending' });
    virtualTranscriptMock.currentSnapshot = { renderedRange: { startIndex: 0, endIndex: 0 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: 2, targetMeasured: true };
    rerender(list('new-segment'));
    act(() => virtualTranscriptMock.rangeChanged?.(virtualTranscriptMock.currentSnapshot));
    const calls = virtualTranscriptMock.physicalSnapshot.mock.calls.length;
    expect(probe!()).toEqual({ kind: 'pending' });
    expect(virtualTranscriptMock.physicalSnapshot).toHaveBeenCalledTimes(calls);
    rerender(list('original-segment'));
    expect(probe!()).toEqual({ kind: 'target', messageId: message.message_id, disposition: 'applied' });
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(1);
  });

  it('does not apply a pending highlight to a new conversation reusing the same row key', () => {
    const listRef = createRef<React.ElementRef<typeof MessageList>>();
    const messages = [makeMessage(1, 'user')];
    virtualTranscriptMock.renderedIndices = new Set();
    const renderList = (conversationId: string) => withConvContext(
      <MessageList
        streamingRequestId={null}
        ref={listRef}
        messages={messages}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId={conversationId}

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
    );
    const { container, rerender } = render(renderList('conv-old'));

    act(() => listRef.current?.scrollToUnitIndex(0));
    virtualTranscriptMock.renderedIndices = new Set([0]);
    rerender(renderList('conv-new'));

    expect(container.querySelector('[data-render-unit-key="msg-1"] .message')).not.toHaveClass('jump-highlight');
  });

  it('shows a pending prompt header even without a prompt or messages', () => {
    const onExpand = vi.fn();
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-preview"
        systemPromptLoading
        onSystemPromptExpand={onExpand}
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-preview', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    expect(screen.getByText('Loading system prompt preview…')).toHaveAttribute('role', 'status');
    const toggle = screen.getByRole('button', { name: 'System prompt preview' });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(onExpand).toHaveBeenCalledTimes(1);
  });

  it('labels the prompt as an inspection-time preview and refreshes on expansion only', () => {
    const onExpand = vi.fn();
    render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1, 'user')]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-preview"
        systemPrompt="Preview contents"
        onSystemPromptExpand={onExpand}
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-preview', generation: 1, transcriptGeneration: 1 } }}
      />,
    ));

    const toggle = screen.getByRole('button', { name: 'System prompt preview' });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('Preview contents')).not.toBeInTheDocument();
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByText("This is an inspection-time preview. Live requests may differ after files change or during a sub-agent's final, restricted turn.")).toBeInTheDocument();
    expect(screen.getByText('Preview contents')).toBeInTheDocument();
    expect(onExpand).toHaveBeenCalledTimes(1);
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('Preview contents')).not.toBeInTheDocument();
    expect(onExpand).toHaveBeenCalledTimes(1);
    fireEvent.click(toggle);
    expect(onExpand).toHaveBeenCalledTimes(2);
  });

  // Toggling the system prompt must not change the VirtualTranscript header's
  // component *type*, only its props. A type swap forces VirtualTranscript to
  // unmount/remount the slot and recompute total list height — a visible
  // scroll hitch. We prove the absence of a remount by stamping a marker on
  // the live header node and asserting it survives the expand toggle.
  it('keeps the system-prompt Header slot mounted across expansion toggles', () => {
    const renderList = (prompt: string) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1, 'user')]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-sysprompt"
        systemPrompt={prompt}
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
    );
    const { container, rerender } = render(renderList('SENTINEL SYSTEM PROMPT'));

    const block = container.querySelector<HTMLElement>('.system-prompt-block');
    expect(block).not.toBeNull();
    // Collapsed initially: the prompt body is not in the DOM.
    expect(container.querySelector('.system-prompt-content')).toBeNull();

    // Stamp the live node; a remount would discard this DOM element.
    block!.dataset['persistMarker'] = 'kept';

    fireEvent.click(container.querySelector('.system-prompt-header')!);

    const afterToggle = container.querySelector<HTMLElement>('.system-prompt-block');
    expect(afterToggle?.dataset['persistMarker']).toBe('kept');
    expect(container.querySelector('.system-prompt-content')).toHaveTextContent(
      'SENTINEL SYSTEM PROMPT',
    );
    rerender(renderList('REFRESHED SYSTEM PROMPT'));
    expect(container.querySelector('.system-prompt-block')).toBe(block);
    expect(container.querySelector('.system-prompt-content')).toHaveTextContent('REFRESHED SYSTEM PROMPT');
  });
});

describe('history scroll acknowledgement + continuity suppression', () => {
  it.each(['nonexistent', 'other-member', 'user-message', 'thinking-aside'])('finishes an exact source-tool jump as missing for %s instead of waiting for nonexistent geometry', kind => {
    const first = { ...makeMessage(1, kind === 'user-message' ? 'user' : 'agent'), content: [{ type: 'tool_use', id: 'own-tool', name: kind === 'thinking-aside' ? 'think' : 'read_file', input: {} }] } as Message;
    const second = { ...makeMessage(2, 'agent'), content: [{ type: 'tool_use', id: 'other-tool', name: 'search', input: {} }] } as Message;
    const command = makeJumpToMessageCommand({ targetMessageId: first.message_id });
    const handled = vi.fn();
    render(withConvContext(<MessageList streamingRequestId={null} messages={[first, second]} pendingMessages={[]}
      convState={idleState} onRetry={vi.fn()} onOpenFile={undefined} conversationId="conv-history"
      sourceCallTarget={{ messageId: first.message_id, toolUseId: kind === 'other-member' ? 'other-tool' : kind === 'user-message' || kind === 'thinking-aside' ? 'own-tool' : 'gone' }}
      transcriptPositioning={{ kind: 'positioning', command }} onHistoryScrollCommandHandled={handled} />));
    expect(handled.mock.calls).toEqual([[{ commandKey: transcriptPositioningCommandKey(command), result: 'target_missing' }]]);
    expect(virtualTranscriptMock.scrollToOwnedIndex).not.toHaveBeenCalled();
    expect(virtualTranscriptMock.scrollToIndex).not.toHaveBeenCalled();
  });

  it('restores a valid reader anchor despite a stale source-tool refinement in the URL', () => {
    const command = makeRestoreAfterPrefixExpansionCommand();
    const handled = vi.fn();
    render(withConvContext(<MessageList streamingRequestId={null} messages={[makeMessage(1), makeMessage(2)]} pendingMessages={[]}
      convState={idleState} onRetry={vi.fn()} onOpenFile={undefined} conversationId="conv-history"
      sourceCallTarget={{ messageId: 'msg-2', toolUseId: 'stale' }}
      transcriptPositioning={transcriptPositioningForCommand(command)} onHistoryScrollCommandHandled={handled} />));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledWith(1, 'start', -24, undefined, 'continuity');
    expect(handled).not.toHaveBeenCalledWith(expect.objectContaining({ result: 'target_missing' }));
  });

  it('reports the full owning key and truthful missing result when no render unit owns the target', () => {
    const command = makeJumpToMessageCommand({ targetMessageId: 'orphan-message' });
    const handled = vi.fn();
    render(withConvContext(<MessageList streamingRequestId={null} messages={[makeMessage(1)]} pendingMessages={[]}
      convState={idleState} onRetry={vi.fn()} onOpenFile={undefined} conversationId="conv-history"
      transcriptPositioning={{ kind: 'positioning', command }} onHistoryScrollCommandHandled={handled} />));
    expect(handled.mock.calls).toEqual([[{ commandKey: transcriptPositioningCommandKey(command), result: 'target_missing' }]]);
    expect(virtualTranscriptMock.scrollToOwnedIndex).not.toHaveBeenCalled();
  });

  it('acknowledges restore commands exactly once after geometric continuity is verified', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const onVisibleRangeChange = vi.fn();

    render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
          onVisibleRangeChange={onVisibleRangeChange}
        />,
      ),
    );

    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledWith(1, 'start', -24, undefined, 'continuity');
    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();

    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 0, endIndex: 0 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision() }));
    virtualTranscriptMock.physicalSnapshot.mockReturnValueOnce({ renderedRange: { startIndex: 0, endIndex: 1 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 1, targetOffset: -30 });
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 0, endIndex: 1 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 1, targetOffset: -30 }));
    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();

    virtualTranscriptMock.physicalSnapshot.mockReturnValueOnce({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 1, endIndex: 1 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 1, targetOffset: -22.5, targetMeasured: true });
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 1, endIndex: 1 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 1, targetOffset: -22.5 }));

    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } })), result: 'applied' });
    expect(onVisibleRangeChange).toHaveBeenCalledTimes(3);

    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision() }));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
  });

  it('does not acknowledge restore when the target is only overscanned, not visible', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();

    render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        />,
      ),
    );

    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 0 },
      viewportTop: 0,
      layoutRevision: virtualTranscriptMock.layoutRevision(),
      targetIndex: 1,
      targetOffset: -24,
    }));

    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();
  });

  it('does not acknowledge restore until the visible target is measured, then finishes exactly once', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const onVisibleRangeChange = vi.fn();
    const renderList = (historyScrollCommand?: HistoryScrollCommand) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={messages}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-history"
        transcriptPositioning={transcriptPositioningForCommand(historyScrollCommand)}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        onVisibleRangeChange={onVisibleRangeChange}
      />,
    );

    const { rerender } = render(renderList());
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 0, endIndex: 2 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision() }));

    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();
    expect(onVisibleRangeChange).toHaveBeenCalledTimes(1);

    virtualTranscriptMock.physicalSnapshot.mockImplementation((targetIndex?: number) => targetIndex === undefined
      ? virtualTranscriptMock.currentSnapshot
      : {
          ...virtualTranscriptMock.currentSnapshot,
          visibleRange: { startIndex: 1, endIndex: 1 },
          targetIndex,
          targetOffset: -24.5,
          targetMeasured: false,
        });
    rerender(renderList(makeRestoreAfterPrefixExpansionCommand()));

    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledWith(1, 'start', -24, undefined, 'continuity');
    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();

    virtualTranscriptMock.physicalSnapshot.mockImplementation((targetIndex?: number) => targetIndex === undefined
      ? virtualTranscriptMock.currentSnapshot
      : {
          ...virtualTranscriptMock.currentSnapshot,
          renderedRange: { startIndex: 0, endIndex: 2 },
          visibleRange: { startIndex: 1, endIndex: 1 },
          targetIndex,
          targetOffset: -24.5,
          targetMeasured: true,
        });
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 1, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: virtualTranscriptMock.layoutRevision(),
      targetIndex: 1,
      targetOffset: -24.5,
      targetMeasured: true,
    }));

    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } })), result: 'applied' });

    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 0, endIndex: 2 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetMeasured: true }));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
  });

  it.each(['idle', 'view-reset', 'replacement'] as const)('rejects child-layout settlement from the old render authority (%s)', (transition) => {
    const command = makeRestoreAfterPrefixExpansionCommand();
    const handled = vi.fn();
    const props = { streamingRequestId: null, messages: [makeMessage(1), makeMessage(2), makeMessage(3)], pendingMessages: [],
      convState: idleState, onRetry: vi.fn(), onOpenFile: undefined, conversationId: 'conv-history', onHistoryScrollCommandHandled: handled };
    const mounted = render(withConvContext(<MessageList {...props} transcriptPositioning={{ kind: 'positioning', command }} />));
    expect(handled).not.toHaveBeenCalled();
    expect(virtualTranscriptMock.positioningAuthority).toEqual({ kind: 'command', commandKey: transcriptPositioningCommandKey(command) });
    virtualTranscriptMock.measureOffsetForIndex.mockReturnValue(-24);
    virtualTranscriptMock.currentSnapshot = { renderedRange: { startIndex: 1, endIndex: 1 }, visibleRange: { startIndex: 1, endIndex: 1 },
      viewportTop: 100, layoutRevision: 2, targetMeasured: true };
    virtualTranscriptMock.publishDuringLayout = true;
    const next: TranscriptPositioningInput = transition === 'replacement'
      ? { kind: 'positioning', command: { ...command, token: 2 } }
      : { kind: 'idle', view: { ...command.view, transcriptGeneration: transition === 'view-reset' ? 2 : 1 } };
    mounted.rerender(withConvContext(<MessageList {...props} transcriptPositioning={next} />));
    expect(handled.mock.calls).toEqual(transition === 'replacement'
      ? [[{ commandKey: transcriptPositioningCommandKey(command), result: 'superseded' }], [{ commandKey: transcriptPositioningCommandKey({ ...command, token: 2 }), result: 'applied' }]] : [[{ commandKey: transcriptPositioningCommandKey(command), result: 'superseded' }]]);
    expect(virtualTranscriptMock.positioningAuthority).toEqual(next.kind === 'positioning'
      ? { kind: 'command', commandKey: transcriptPositioningCommandKey(next.command) } : { kind: 'absent' });
  });

  it.each(['idle', 'user-interrupted', 'replacement'] as const)('cancels only the finished physical owner before acknowledging supersession (%s)', (transition) => {
    const command = makeRestoreAfterPrefixExpansionCommand();
    const owner = transcriptPositioningCommandKey(command);
    const onHistoryScrollCommandHandled = vi.fn(() => {
      expect(virtualTranscriptMock.cancelPosition).toHaveBeenCalledWith(owner);
    });
    const props = {
      streamingRequestId: null, messages: [makeMessage(1), makeMessage(2), makeMessage(3)], pendingMessages: [],
      convState: idleState, onRetry: vi.fn(), onOpenFile: undefined, conversationId: 'conv-history', onHistoryScrollCommandHandled,
    };
    const { container, rerender } = render(withConvContext(<MessageList {...props} transcriptPositioning={{ kind: 'positioning', command }} />));
    if (transition === 'user-interrupted') fireEvent.wheel(container.querySelector('#messages')!, { deltaY: 10 });
    else rerender(withConvContext(<MessageList {...props} transcriptPositioning={transition === 'idle'
      ? { kind: 'idle', view: command.view }
      : { kind: 'positioning', command: { ...command, token: 2 } }} />));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(command), result: 'superseded' });
    expect(virtualTranscriptMock.cancelPosition.mock.calls).toEqual([[owner]]);
    expect(virtualTranscriptMock.scrollToOwnedIndex.mock.calls[0]?.[0]).toBe(owner);
    if (transition === 'replacement') {
      expect(virtualTranscriptMock.scrollToOwnedIndex.mock.calls.at(-1)?.[0]).toBe(transcriptPositioningCommandKey({ ...command, token: 2 }));
    }
  });

  it('suppresses continuity until user input releases it before machine interaction dispatch', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const onVisibleRangeChange = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
          onVisibleRangeChange={onVisibleRangeChange}
        />,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).not.toHaveBeenCalled();

    fireEvent.wheel(scroller, { deltaY: 10 });
    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).not.toHaveBeenCalled();
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } })), result: 'superseded' });

    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 0, endIndex: 0 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision() }));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);

    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).toHaveBeenCalledTimes(1);
  });

  it('supersedes active restore when a suppressed scroll diverges from the desired offset', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        />,
      ),
    );

    virtualTranscriptMock.physicalSnapshot.mockReturnValue({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: 7, targetIndex: 1, targetOffset: -30 });

    fireEvent.scroll(container.querySelector<HTMLElement>('#messages')!);

    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } })), result: 'superseded' });
  });

  it('uses one atomic snapshot when scrollTop changes during suppressed-scroll observation', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        />,
      ),
    );

    virtualTranscriptMock.physicalSnapshot.mockImplementation((targetIndex?: number) => ({
      renderedRange: { startIndex: 1, endIndex: 2 },
      visibleRange: { startIndex: 1, endIndex: 1 },
      viewportTop: 99,
      layoutRevision: 8,
      ...(targetIndex === undefined ? {} : { targetIndex, targetOffset: -30 }),
    }));

    fireEvent.scroll(container.querySelector<HTMLElement>('#messages')!);

    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } })), result: 'superseded' });
    expect(virtualTranscriptMock.measureOffsetForIndexAtSnapshot).not.toHaveBeenCalled();
  });

  it('does not supersede active restore when a suppressed scroll remains within desired offset tolerance', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        />,
      ),
    );

    virtualTranscriptMock.physicalSnapshot.mockImplementation((targetIndex?: number) => ({
      renderedRange: { startIndex: 1, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 0 },
      viewportTop: 0,
      layoutRevision: 7,
      ...(targetIndex === undefined ? {} : { targetIndex, targetOffset: -22.5 }),
    }));

    fireEvent.scroll(container.querySelector<HTMLElement>('#messages')!);

    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();
  });

  it('range acknowledgement releases suppression for subsequent continuity handling', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const onVisibleRangeChange = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
          onVisibleRangeChange={onVisibleRangeChange}
        />,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).not.toHaveBeenCalled();

    virtualTranscriptMock.physicalSnapshot.mockReturnValueOnce({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 1, endIndex: 1 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 1, targetOffset: -24, targetMeasured: true });
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 1, endIndex: 1 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 1, targetOffset: -24, targetMeasured: true }));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);

    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).toHaveBeenCalledTimes(1);
  });


  it('uses a fresh atomic physical snapshot while awaiting physical observation', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        />,
      ),
    );

    virtualTranscriptMock.physicalSnapshot.mockReturnValue({
      renderedRange: { startIndex: 1, endIndex: 2 },
      visibleRange: { startIndex: 1, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 9,
      targetIndex: 1,
      targetOffset: -24,
      targetMeasured: true,
    });

    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 0 },
      viewportTop: 0,
      layoutRevision: 3,
    }));

    expect(virtualTranscriptMock.physicalSnapshot).toHaveBeenCalledWith(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } })), result: 'applied' });
  });

  it('reports only the true positive-area visible range when rendered and visible ranges differ', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onVisibleRangeChange = vi.fn();
    render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } }}
          onVisibleRangeChange={onVisibleRangeChange}
        />,
      ),
    );

    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 1, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 5,
    }));

    expect(onVisibleRangeChange).toHaveBeenCalledWith({ startIndex: 1, endIndex: 1 });
    expect(onVisibleRangeChange).not.toHaveBeenCalledWith({ startIndex: 0, endIndex: 2 });
  });

  it('does not acknowledge continuity from range alone when measured geometry is outside tolerance', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        />,
      ),
    );

    virtualTranscriptMock.measureOffsetForIndex.mockReturnValue(-21.5);
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision() }));
    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();
  });

  it('clears suppressed continuity when a newer restore command supersedes the old one', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const onVisibleRangeChange = vi.fn();
    const currentHistoryView = { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 };
    const renderList = (historyScrollCommand: HistoryScrollCommand) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={messages}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-history"
        transcriptPositioning={transcriptPositioningForCommand(historyScrollCommand)}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        onVisibleRangeChange={onVisibleRangeChange}
      />,
    );

    const { container, rerender } = render(renderList(makeRestoreAfterPrefixExpansionCommand({ token: 1, messageId: 'msg-2', view: currentHistoryView })));
    const scroller = container.querySelector<HTMLElement>('#messages')!;

    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).not.toHaveBeenCalled();

    rerender(renderList(makeRestoreAfterPrefixExpansionCommand({ token: 2, messageId: 'msg-3', view: currentHistoryView })));
    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).not.toHaveBeenCalled();

    virtualTranscriptMock.physicalSnapshot.mockReturnValueOnce({ renderedRange: { startIndex: 2, endIndex: 2 }, visibleRange: { startIndex: 2, endIndex: 2 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 2, targetOffset: -24, targetMeasured: true });
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 2, endIndex: 2 }, visibleRange: { startIndex: 2, endIndex: 2 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 2, targetOffset: -24, targetMeasured: true }));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(2);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } })), result: 'superseded' });
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 2, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 }, messageId: 'msg-3' })), result: 'applied' });
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenLastCalledWith(2, 'start', -24, undefined, 'continuity');
    expect(virtualTranscriptMock.completePosition).toHaveBeenCalledTimes(1);
    expect(virtualTranscriptMock.completePosition).toHaveBeenCalledWith(transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 2, view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 }, messageId: 'msg-3' })));
  });

  it('does not acknowledge jump until the visible target is measured, then finishes exactly once', () => {
    const view = { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 };
    const command = makeJumpToMessageCommand({ token: 1, targetMessageId: 'msg-2', view });
    const onHistoryScrollCommandHandled = vi.fn();
    const renderList = (historyScrollCommand: HistoryScrollCommand | null) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1, 'user'), makeMessage(2, 'user')]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-history"
        transcriptPositioning={transcriptPositioningForCommand(historyScrollCommand)}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
      />,
    );

    virtualTranscriptMock.physicalSnapshot.mockImplementation((targetIndex?: number) => targetIndex === undefined
      ? virtualTranscriptMock.currentSnapshot
      : {
          ...virtualTranscriptMock.currentSnapshot,
          renderedRange: { startIndex: 0, endIndex: 1 },
          visibleRange: { startIndex: 1, endIndex: 1 },
          targetIndex,
          targetOffset: 0,
          targetMeasured: false,
        });

    render(renderList(command));

    expect(virtualTranscriptMock.completePosition).not.toHaveBeenCalled();
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledWith(1, 'start');
    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();

    virtualTranscriptMock.physicalSnapshot.mockImplementation((targetIndex?: number) => targetIndex === undefined
      ? virtualTranscriptMock.currentSnapshot
      : {
          ...virtualTranscriptMock.currentSnapshot,
          renderedRange: { startIndex: 0, endIndex: 1 },
          visibleRange: { startIndex: 1, endIndex: 1 },
          targetIndex,
          targetOffset: 0,
          targetMeasured: true,
        });
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 1 },
      visibleRange: { startIndex: 1, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: virtualTranscriptMock.layoutRevision(),
      targetIndex: 1,
      targetOffset: 0,
      targetMeasured: true,
    }));

    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(command), result: 'applied' });

    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 1 },
      visibleRange: { startIndex: 1, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: virtualTranscriptMock.layoutRevision(),
      targetIndex: 1,
      targetOffset: 0,
      targetMeasured: true,
    }));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(virtualTranscriptMock.completePosition).toHaveBeenCalledTimes(1);
    expect(virtualTranscriptMock.completePosition).toHaveBeenCalledWith(transcriptPositioningCommandKey(command));
  });

  it('supersedes an active restore when its command disappears', () => {
    const view = { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 };
    const command = makeRestoreAfterPrefixExpansionCommand({ token: 1, view });
    const onHistoryScrollCommandHandled = vi.fn();
    const renderList = (historyScrollCommand: HistoryScrollCommand | null) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1, 'user'), makeMessage(2, 'user')]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-history"
        transcriptPositioning={transcriptPositioningForCommand(historyScrollCommand)}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
      />,
    );

    const { rerender } = render(renderList(command));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(1);

    rerender(renderList(null));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view })), result: 'superseded' });
  });

  it('supersedes a genuinely unmounted active owner exactly once', async () => {
    const view = { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 };
    const command = makeRestoreAfterPrefixExpansionCommand({ token: 1, view });
    const onHistoryScrollCommandHandled = vi.fn();

    const { unmount } = render(withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1, 'user'), makeMessage(2, 'user')]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-history"
        transcriptPositioning={transcriptPositioningForCommand(command)}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
      />,
    ));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(1);

    unmount();
    await flushMicrotasks();

    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view })), result: 'superseded' });
  });

  it('reconciles transcript positioning in layout before sibling passive effects observe it', async () => {
    const phases: string[] = [];
    const command = makeJumpToMessageCommand({ token: 1, targetMessageId: 'msg-2', view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } });

    function PassiveProbe() {
      useEffect(() => {
        phases.push(`passive:${virtualTranscriptMock.scrollToIndex.mock.calls.length}`);
      }, []);
      return null;
    }

    render(withConvContext(
      <>
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user'), makeMessage(2, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(command)}
        />
        <PassiveProbe />
      </>,
    ));

    await flushMicrotasks();

    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(1);
    expect(phases).toEqual(['passive:1']);
  });

  it('does not let StrictMode setup-cleanup-setup terminally supersede a mounted command', () => {
    const view = { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 };
    const command = makeRestoreAfterPrefixExpansionCommand({ token: 1, view });
    const onHistoryScrollCommandHandled = vi.fn();

    render(withConvContext(
      <StrictMode>
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user'), makeMessage(2, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(command)}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        />
      </StrictMode>,
    ));

    virtualTranscriptMock.physicalSnapshot.mockReturnValueOnce({ renderedRange: { startIndex: 1, endIndex: 1 }, visibleRange: { startIndex: 1, endIndex: 1 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 1, targetOffset: -24, targetMeasured: true });
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 1, endIndex: 1 }, visibleRange: { startIndex: 1, endIndex: 1 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision(), targetIndex: 1, targetOffset: -24, targetMeasured: true }));

    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(command), result: 'applied' });
  });

  it('supersedes a pending jump exactly once when a newer jump replaces it', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const view = { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 };
    const renderList = (command: HistoryScrollCommand) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={messages}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-history"
        transcriptPositioning={transcriptPositioningForCommand(command)}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
      />,
    );

    const { rerender } = render(renderList(makeJumpToMessageCommand({ token: 1, targetMessageId: 'msg-2', view })));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledWith(1, 'start');

    rerender(renderList(makeJumpToMessageCommand({ token: 2, targetMessageId: 'msg-3', view })));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeJumpToMessageCommand({ token: 1, targetMessageId: 'msg-2', view })), result: 'superseded' });
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenLastCalledWith(2, 'start');

    rerender(renderList(makeJumpToMessageCommand({ token: 2, targetMessageId: 'msg-3', view })));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
  });

  it('supersedes a pending jump exactly once when its command disappears', () => {
    const view = { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 };
    const command = makeJumpToMessageCommand({ token: 1, targetMessageId: 'msg-2', view });
    const onHistoryScrollCommandHandled = vi.fn();
    const renderList = (historyScrollCommand: HistoryScrollCommand | null) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1, 'user'), makeMessage(2, 'user')]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId="conv-history"
        transcriptPositioning={transcriptPositioningForCommand(historyScrollCommand)}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
      />,
    );

    const { rerender } = render(renderList(command));
    expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalledTimes(1);

    rerender(renderList(null));
    rerender(renderList(null));
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeJumpToMessageCommand({ token: 1, targetMessageId: 'msg-2', view })), result: 'superseded' });
  });

  it('supersedes a pending jump exactly once on user interaction', () => {
    const view = { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 };
    const onHistoryScrollCommandHandled = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user'), makeMessage(2, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeJumpToMessageCommand({ token: 1, targetMessageId: 'msg-2', view }))}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        />,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    fireEvent.wheel(scroller, { deltaY: 10 });
    fireEvent.pointerDown(scroller);

    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeJumpToMessageCommand({ token: 1, targetMessageId: 'msg-2', view })), result: 'superseded' });
  });

  it('clears suppressed continuity on conversation change', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const onVisibleRangeChange = vi.fn();
    const renderList = (conversationId: string, token: number) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={messages}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId={conversationId}
        transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand({ token, view: { conversationId, generation: 1, transcriptGeneration: 1 } }))}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
        onVisibleRangeChange={onVisibleRangeChange}
      />,
    );

    const { container, rerender } = render(renderList('conv-history-a', 1));
    const scroller = container.querySelector<HTMLElement>('#messages')!;
    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).not.toHaveBeenCalled();

    rerender(renderList('conv-history-b', 2));
    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).not.toHaveBeenCalled();
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledTimes(1);
    expect(onHistoryScrollCommandHandled).toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history-a', generation: 1, transcriptGeneration: 1 } })), result: 'superseded' });
  });

  it('does not let a stale history range callback acknowledge a new conversation with overlapping indices', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const renderList = (conversationId: string, token: number) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={messages}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId={conversationId}
        transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand({ token, view: { conversationId, generation: 1, transcriptGeneration: 1 } }))}
        onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
      />,
    );

    const { rerender } = render(renderList('conv-history-a', 1));
    virtualTranscriptMock.measureOffsetForIndex.mockReturnValue(-21.5);
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision() }));
    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();

    rerender(renderList('conv-history-b', 2));
    act(() => virtualTranscriptMock.rangeChanged?.({ renderedRange: { startIndex: 1, endIndex: 2 }, visibleRange: { startIndex: 0, endIndex: 0 }, viewportTop: 0, layoutRevision: virtualTranscriptMock.layoutRevision() }));

    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalledWith({ commandKey: transcriptPositioningCommandKey(makeRestoreAfterPrefixExpansionCommand({ token: 1, view: { conversationId: 'conv-history-a', generation: 1, transcriptGeneration: 1 } })), result: 'applied' });
  });

  it('keeps suppressed continuity local to the unmounted lifecycle', () => {
    const messages = [makeMessage(1, 'user'), makeMessage(2, 'user'), makeMessage(3, 'user')];
    const onHistoryScrollCommandHandled = vi.fn();
    const onVisibleRangeChange = vi.fn();
    const { container, unmount } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          transcriptPositioning={transcriptPositioningForCommand(makeRestoreAfterPrefixExpansionCommand())}
          onHistoryScrollCommandHandled={onHistoryScrollCommandHandled}
          onVisibleRangeChange={onVisibleRangeChange}
        />,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    fireEvent.scroll(scroller);
    expect(onVisibleRangeChange).not.toHaveBeenCalled();

    unmount();
    expect(onHistoryScrollCommandHandled).not.toHaveBeenCalled();
  });
});

describe('history expansion feedback', () => {
  it('loads earlier history when a navigation-owned viewport is dragged to the loaded start', async () => {
    const onLoadOlderMessages = vi.fn();
    const listRef = createRef<React.ElementRef<typeof MessageList>>();
    virtualTranscriptMock.captureVisibleAnchor.mockReturnValue({ key: 'msg-1', index: 0, offset: 14 });

    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          ref={listRef}
          messages={[makeMessage(1, 'user'), makeMessage(2, 'agent'), makeMessage(3, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-nav-history"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-nav-history', generation: 1, transcriptGeneration: 1 } }}
        />,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 1000 });
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, get: () => 0 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    act(() => virtualTranscriptMock.pinnedChanged?.(false));

    // A jump takes the viewport, then the reader takes over and drags upward.
    act(() => listRef.current?.scrollToUnitIndex(2));
    fireEvent.pointerDown(scroller);

    // The drag reaches the loaded-history boundary and stops there. The
    // scroll handler gated on the previously published range and skipped the
    // request, so the range publish is the only remaining chance to acquire —
    // and the viewport moved because the reader moved it.
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 2,
    }));

    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalledTimes(1));
    // Admitted because the reader moved the viewport, so it has to restore to
    // where the reader is — not to the tail.
    expect(onLoadOlderMessages).toHaveBeenCalledWith({
      kind: 'reader_anchor',
      messageId: 'msg-1',
      viewportStartOffset: 14,
    });
  });

  it('shift+space pages upward and asks for earlier history', async () => {
    const onLoadOlderMessages = vi.fn();
    virtualTranscriptMock.captureVisibleAnchor.mockReturnValue({ key: 'msg-1', index: 0, offset: 14 });
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user'), makeMessage(2, 'agent'), makeMessage(3, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-shift-space"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-shift-space', generation: 1, transcriptGeneration: 1 } }}
        />,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 1000 });
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, get: () => 0 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 2,
    }));
    onLoadOlderMessages.mockClear();

    // The same key means opposite directions. Clamped at the start of loaded
    // history, no scroll event follows, so classifying this as downward
    // leaves the reader with no way to ask for more.
    fireEvent.keyDown(scroller, { key: ' ', shiftKey: true });

    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalled());
  });


  it('automatically loads earlier history when the reader approaches the loaded start', async () => {
    const onLoadOlderMessages = vi.fn();
    virtualTranscriptMock.captureVisibleAnchor.mockReturnValue({ key: 'msg-1', index: 0, offset: 14 });
    virtualTranscriptMock.currentSnapshot = {
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 1,
      targetMeasured: false,
    };

    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user'), makeMessage(2, 'agent'), makeMessage(3, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } }}
        />,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 1000 });
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, get: () => 0 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    fireEvent.wheel(scroller, { deltaY: -50 });
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 2, endIndex: 2 },
      viewportTop: 240,
      layoutRevision: 2,
    }));
    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalledTimes(1));
    expect(onLoadOlderMessages).toHaveBeenCalledWith({
      kind: 'reader_anchor',
      messageId: 'msg-1',
      viewportStartOffset: 14,
    });

    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 3,
    }));
    expect(onLoadOlderMessages).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('button', { name: /load earlier history/i })).not.toBeInTheDocument();
  });

  it('loads when upward intent starts while the reader is already at the loaded start', async () => {
    const onLoadOlderMessages = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } }}
        />,
      ),
    );
    virtualTranscriptMock.currentSnapshot = {
      renderedRange: { startIndex: 0, endIndex: 0 },
      visibleRange: { startIndex: 0, endIndex: 0 },
      viewportTop: 0,
      layoutRevision: 1,
      targetMeasured: false,
    };
    const scroller = container.querySelector<HTMLElement>('#messages')!;
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 1000 });
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, get: () => 0 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    fireEvent.wheel(scroller, { deltaY: -50 });

    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalledTimes(1));
  });

  it('loads on upward intent when the expanded header leaves no message row visible', async () => {
    const onLoadOlderMessages = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } }}
        />,
      ),
    );
    virtualTranscriptMock.currentSnapshot = {
      renderedRange: { startIndex: 0, endIndex: 0 },
      visibleRange: null,
      viewportTop: 0,
      layoutRevision: 1,
      targetMeasured: false,
    };
    const scroller = container.querySelector<HTMLElement>('#messages')!;
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 1000 });
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, get: () => 0 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    fireEvent.wheel(scroller, { deltaY: -50 });

    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalledWith({ kind: 'reader_viewport' }));
    expect(virtualTranscriptMock.preserveViewportOnNextItemsChange).toHaveBeenCalledTimes(1);
    expect(virtualTranscriptMock.captureVisibleAnchor).not.toHaveBeenCalled();
  });

  it('loads from upward scrollbar movement after a navigation-owned viewport reaches the boundary', async () => {
    const onLoadOlderMessages = vi.fn();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } }}
        />,
      ),
    );
    virtualTranscriptMock.currentSnapshot = {
      renderedRange: { startIndex: 0, endIndex: 0 },
      visibleRange: { startIndex: 0, endIndex: 0 },
      viewportTop: 100,
      layoutRevision: 1,
      targetMeasured: false,
    };
    virtualTranscriptMock.captureVisibleAnchor.mockReturnValue({ key: 'msg-1', index: 0, offset: 10 });
    const scroller = container.querySelector<HTMLElement>('#messages')!;
    let scrollTop = 100;
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 1000 });
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, get: () => scrollTop });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    act(() => virtualTranscriptMock.rangeChanged?.({ ...virtualTranscriptMock.currentSnapshot }));

    scrollTop = 0;
    fireEvent.scroll(scroller);

    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalledWith({
      kind: 'reader_anchor',
      messageId: 'msg-1',
      viewportStartOffset: 10,
    }));
  });

  it('shows a compact retry only after automatic earlier-history loading fails', async () => {
    const onLoadOlderMessages = vi.fn();
    render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          hasOlderMessages
          olderHistoryError="network unavailable"
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-history', generation: 1, transcriptGeneration: 1 } }}
        />,
      ),
    );

    virtualTranscriptMock.currentSnapshot = {
      renderedRange: { startIndex: 0, endIndex: 0 },
      visibleRange: { startIndex: 0, endIndex: 0 },
      viewportTop: 0,
      layoutRevision: 1,
      targetMeasured: false,
    };

    expect(screen.getByRole('alert')).toHaveTextContent('Could not load earlier history: network unavailable');
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalledWith({ kind: 'following_tail' }));
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 0 },
      visibleRange: { startIndex: 0, endIndex: 0 },
      viewportTop: 0,
      layoutRevision: 2,
    }));
    expect(onLoadOlderMessages).toHaveBeenCalledTimes(1);
  });

  it('drops a scheduled retry when the conversation view is replaced', async () => {
    const onLoadOlderMessages = vi.fn();
    const renderList = (conversationId: string) => withConvContext(
      <MessageList
        streamingRequestId={null}
        messages={[makeMessage(1, 'user')]}
        pendingMessages={[]}
        convState={idleState}
        onRetry={vi.fn()}
        onOpenFile={undefined}
        conversationId={conversationId}
        hasOlderMessages
        olderHistoryError="network unavailable"
        onLoadOlderMessages={onLoadOlderMessages}
        transcriptPositioning={{ kind: 'idle', view: { conversationId, generation: 1, transcriptGeneration: 1 } }}
      />,
    );
    const { rerender } = render(renderList('conversation-a'));

    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    rerender(renderList('conversation-b'));
    await act(async () => Promise.resolve());

    expect(onLoadOlderMessages).not.toHaveBeenCalled();
  });

  it('renders deep-link failures after coverage becomes complete', () => {
    render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[makeMessage(1, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-history"
          hasOlderMessages={false}
          olderHistoryError="Message target-message was not found"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    expect(screen.getByRole('alert')).toHaveTextContent(
      'Could not load earlier history: Message target-message was not found',
    );
    expect(screen.queryByRole('button', { name: /earlier history/i })).not.toBeInTheDocument();
  });
});

describe('render-unit identity across state ticks', () => {
  it('does not re-render mounted agent rows on a conversation state tick', () => {
    // Same store and same prop identities across rerenders — only convState
    // changes, exactly like a state tick arriving over SSE.
    const store = new ConversationStore();
    const wrap = (el: React.ReactElement) => (
      <ConversationContext.Provider value={store}>{el}</ConversationContext.Provider>
    );
    const messages = [
      makeMessage(1, 'user'),
      makeMessage(2, 'agent'),
      makeMessage(3, 'agent'),
    ];
    const pending: never[] = [];
    const onRetry = vi.fn();

    const { rerender } = render(
      wrap(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={pending}
          convState={idleState}
          onRetry={onRetry}
          onOpenFile={undefined}
          conversationId="conv-memo-identity"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );
    const mountCount = agentRenderCounter.count;
    expect(mountCount).toBeGreaterThan(0);

    // State tick: idle -> awaiting_llm. No message changed, no active tool
    // changed — a rebuild of historical units here would hand every
    // AgentMessage a fresh toolResultsByUseId Map and defeat its memo.
    rerender(
      wrap(
        <MessageList
          streamingRequestId={null}
          messages={messages}
          pendingMessages={pending}
          convState={{ type: 'awaiting_llm' }}
          onRetry={onRetry}
          onOpenFile={undefined}
          conversationId="conv-memo-identity"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );
    expect(agentRenderCounter.count).toBe(mountCount);

    // Sanity check that the counter is live: an actual message change does
    // re-render agent rows.
    rerender(
      wrap(
        <MessageList
          streamingRequestId={null}
          messages={[...messages, makeMessage(4, 'agent')]}
          pendingMessages={pending}
          convState={{ type: 'awaiting_llm' }}
          onRetry={onRetry}
          onOpenFile={undefined}
          conversationId="conv-memo-identity"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );
    expect(agentRenderCounter.count).toBeGreaterThan(mountCount);
  });
});

// Tests for the manual auto-follow callback (handleTotalListHeightChanged).
// VirtualTranscript is mocked as a passthrough, so these tests call the captured
// `totalExtentChanged` callback directly and assert whether the shared
// `scrollToIndex` mock was called. This exercises the pin/no-pin logic,
// first-non-empty snap, and viewport-shrink handling without a real
// virtualization layer.
describe('handleTotalListHeightChanged', () => {
  function setupScroller(scroller: HTMLElement, opts: {
    scrollHeight: number;
    scrollTop: number;
    clientHeight: number;
  }) {
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => opts.scrollHeight });
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, get: () => opts.scrollTop, set: () => {} });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => opts.clientHeight });
  }

  it('re-snaps to bottom when pinned and height grows', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-reSnap"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    // Simulate: user at bottom, height grows from 500 to 600
    setupScroller(scroller, { scrollHeight: 600, scrollTop: 100, clientHeight: 500 });
    // First call seeds the baseline via the conversation-switch handler
    // (lastSeenConvIdRef starts undefined) — no snap on initial mount
    act(() => virtualTranscriptMock.totalExtentChanged?.(500));
    // Engage (downward wheel) so the assertion exercises the pin branch,
    // not the pre-engagement settle rescue.
    fireEvent.wheel(scroller, { deltaY: 50 });
    // Clear so we only observe the re-snap
    virtualTranscriptMock.scrollToTail.mockClear();
    // Second call: height grew, user was at bottom (oldFromBottom = 500 - 100 - 500 = -100 <= 100)
    setupScroller(scroller, { scrollHeight: 600, scrollTop: 100, clientHeight: 500 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(600));

    expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
  });

  it('does NOT re-snap when scrolled up past threshold and height grows', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-no-yank"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    // Seed baseline via the conversation-switch handler (no snap on mount)
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    // The user got scrolled-up by scrolling — engagement releases the
    // pre-engagement settle rescue (which re-snaps unconditionally).
    fireEvent.wheel(scroller, { deltaY: -50 });
    // Clear so we only observe subsequent calls
    virtualTranscriptMock.scrollToTail.mockClear();

    // User scrolled up: scrollTop = 0, but content is tall (prevHeight = 1000)
    // oldFromBottom = 1000 - 0 - 400 = 600 > 100 — well past the threshold.
    // Height grows further, but user is scrolled up, so no re-snap.
    setupScroller(scroller, { scrollHeight: 1200, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1200));

    expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
  });

  it('snaps to bottom on first non-empty update after mounting empty', () => {
    // Mount with empty messages, then add messages
    const { container, rerender } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-empty-first"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    // No content yet — callback should not snap
    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 0, scrollTop: 0, clientHeight: 500 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(0));
    expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();

    // Messages arrive
    rerender(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'))}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-empty-first"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    // First non-empty height measurement — should snap
    setupScroller(scroller, { scrollHeight: 600, scrollTop: 0, clientHeight: 500 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(600));
    expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
  });

  it('does NOT snap on delayed height delta after conversation switch (no scroll-yank)', () => {
    // Mount conversation A with messages
    const historicalA = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container, rerender } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historicalA}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-A"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    // Seed baseline for conversation A.
    // The first measurement goes through the conversation-switch handler
    // (lastSeenConvIdRef starts undefined), which seeds the baseline
    // WITHOUT scrolling — initialTopMostItemIndex already placed the
    // viewport for a conversation that mounted with messages.
    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(500));
    expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();

    // Clear mock to track new calls
    virtualTranscriptMock.scrollToTail.mockClear();

    // Switch to conversation B (also has messages)
    const historicalB = Array.from({ length: 3 }, (_, i) => makeMessage(i + 10, 'user'));
    rerender(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historicalB}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-B"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    // VirtualTranscript re-keys on the conversationId change: the mock mounts a
    // FRESH scroller element, so re-query — the old `scroller` handle is
    // detached and mutating it would not affect what the component reads.
    const scrollerB = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scrollerB, { scrollHeight: 1000, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    // The conversation-switch handler seeds the baseline; should NOT snap
    // because hasSeenContentRef is seeded true (B already has messages)
    expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
    // The user scrolled up in B — engagement releases the settle rescue.
    fireEvent.wheel(scrollerB, { deltaY: -50 });

    // Now a delayed height delta arrives (e.g. code highlighter mount)
    // while the user is scrolled up in conversation B.
    // oldFromBottom = 1000 - 0 - 400 = 600 > 100
    setupScroller(scrollerB, { scrollHeight: 1100, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    // Should NOT snap — user is scrolled up, this is not a first-content case
    expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
  });

  it('re-snaps to bottom on pre-engagement height deltas even when stranded far from bottom', async () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-stranded-mount"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    // Mount stranding: VirtualTranscript's initial tail placement was computed
    // against early estimates; a huge correction lands and the viewport is
    // left at the top. The user has not interacted yet.
    setupScroller(scroller, { scrollHeight: 48000, scrollTop: 0, clientHeight: 600 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(48000));

    // The settle snap writes scrollTop directly (a DOM snap cannot be
    // aborted by VirtualTranscript's measurement loop, unlike scrollToIndex). Record it.
    const written: number[] = [];
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 12000000 });
    Object.defineProperty(scroller, 'scrollTop', {
      configurable: true,
      get: () => 0,
      set: (v: number) => written.push(v),
    });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 600 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(12000000));
    // The snap is deferred one frame so VirtualTranscript's own compensation for
    // the triggering delta has already been applied.
    await act(() => new Promise((r) => requestAnimationFrame(() => r(undefined))));

    // Distance from bottom is enormous, but without user engagement the
    // list is still settling — it must recover to the bottom.
    expect(written).toContain(12000000);
  });

  it('settle watch corrects a silent stranding (no further events) within its window', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={idleState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-silent-strand"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      // Silent stranding: after the first (seeding) measurement, VirtualTranscript's
      // placement leaves the viewport off the bottom WITHOUT emitting any
      // further height delta or scroll event. Only the settle watch can see
      // this.
      const written: number[] = [];
      Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 12000000 });
      Object.defineProperty(scroller, 'scrollTop', {
        configurable: true,
        get: () => 11951000, // ~48k off the bottom
        set: (v: number) => written.push(v),
      });
      Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 600 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(12000000));

      act(() => vi.advanceTimersByTime(500));
      expect(written).toContain(12000000);

      // Engagement stops the watch: no more corrections after the user
      // takes over.
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      written.length = 0;
      act(() => vi.advanceTimersByTime(1000));
      expect(written).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it('does not fight scroll-only inputs (keyboard, find-in-page) after the settle window', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={idleState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-scroll-only"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      // Pinned mount; the seeding measurement starts the settle window.
      setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

      // Settle window (3s) elapses without any user engagement.
      act(() => vi.advanceTimersByTime(3500));
      virtualTranscriptMock.scrollToTail.mockClear();

      // Scroll-only input: browser find-in-page (or PageUp on a focused
      // row) jumps the viewport up. Emits ONLY a scroll event — no
      // touch/wheel/pointer, so engagement is never marked.
      const written: number[] = [];
      Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 1000 });
      Object.defineProperty(scroller, 'scrollTop', {
        configurable: true,
        get: () => 100,
        set: (v: number) => written.push(v),
      });
      Object.defineProperty(scroller, 'clientHeight', { configurable: true, get: () => 400 });
      fireEvent.scroll(scroller);

      // A later height delta (image load, highlighter) must go through the
      // normal distance-based pin logic — the user is 500px up, so no snap
      // and no settle write.
      Object.defineProperty(scroller, 'scrollHeight', { configurable: true, get: () => 1100 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
      act(() => vi.advanceTimersByTime(500));

      expect(written).toHaveLength(0);
      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([
    ['moved touch cancellation', (scroller: HTMLElement, rerender: (ui: React.ReactElement) => void) => {
      void rerender;
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      fireEvent.touchMove(scroller, { touches: [{}] });
      // The gesture leaves the pin zone before cancelling — a cancel inside
      // the zone would legitimately confirm tail return instead.
      act(() => virtualTranscriptMock.pinnedChanged?.(false));
      fireEvent.touchCancel(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
    }],
    ['conversation reset', (_scroller: HTMLElement, rerender: (ui: React.ReactElement) => void) => {
      rerender(withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'))}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-after-deferred-follow"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ));
    }],
  ])('revalidates deferred tail follow after %s', async (_name, transferOwnership) => {
    let releaseFrame: FrameRequestCallback | null = null;
    const requestAnimationFrameSpy = vi
      .spyOn(window, 'requestAnimationFrame')
      .mockImplementation((callback) => {
        releaseFrame = callback;
        return 42;
      });
    const cancelAnimationFrameSpy = vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const { container, rerender } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={idleState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-deferred-follow"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );
      const scroller = container.querySelector<HTMLElement>('#messages')!;
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      fireEvent.pointerDown(scroller);
      releaseFrame = null;
      virtualTranscriptMock.scrollToTail.mockClear();

      rerender(withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={[...historical, makeMessage(6, 'user')]}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-deferred-follow"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ));
      await waitFor(() => expect(releaseFrame).not.toBeNull());

      transferOwnership(scroller, rerender);
      act(() => releaseFrame?.(performance.now()));

      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
    } finally {
      requestAnimationFrameSpy.mockRestore();
      cancelAnimationFrameSpy.mockRestore();
    }
  });

  it('marks unread tail content when a gesture suppresses the pinned snap during tail growth', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const subAgentsState: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [],
      completed_results: [],
    };
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={subAgentsState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-suppressed-unread"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(500));
    virtualTranscriptMock.scrollToTail.mockClear();

    // The user starts dragging up (still within the pin threshold) and
    // VirtualTranscript reports them off the bottom.
    act(() => virtualTranscriptMock.pinnedChanged?.(false));
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{}] });

    // Genuine tail growth (sub-agents phase) lands while the gesture
    // suppresses the snap. oldFromBottom = 500 - 100 - 400 = 0 (pinned).
    setupScroller(scroller, { scrollHeight: 600, scrollTop: 100, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(600));

    // The snap was suppressed, but the unread signal must not be swallowed:
    // this may be the last growth event before the phase ends.
    expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();
  });

  it('user engagement releases the pre-engagement settle rescue', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-engaged"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    // Any pointer interaction with the list counts as engagement.
    fireEvent.pointerDown(scroller);
    virtualTranscriptMock.scrollToTail.mockClear();

    // Pointer interaction exits mount rescue into normal durable follow.
    // It does not claim reading ownership without upward movement.
    setupScroller(scroller, { scrollHeight: 1200, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1200));
    expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
  });

  it('follows a pinned user even when VirtualTranscript model height disagrees with DOM scrollHeight', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-model-bias"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    // User is 32px from the DOM bottom (600 - 168 - 400) — pinned. But
    // VirtualTranscript's model total is 675: a +75 estimate bias, as accumulates on
    // long conversations with many unmeasured rows. A model-based pin check
    // computes 675 - 168 - 400 = 107 > 100 and wrongly drops auto-follow.
    setupScroller(scroller, { scrollHeight: 600, scrollTop: 168, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(675));
    // Engage (downward wheel: no upward-suppression armed) so the assertion
    // exercises the distance-based pin branch, not the settle rescue.
    fireEvent.wheel(scroller, { deltaY: 50 });
    virtualTranscriptMock.scrollToTail.mockClear();

    // Tail content arrives: model 675 -> 775, DOM 600 -> 700.
    setupScroller(scroller, { scrollHeight: 700, scrollTop: 168, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(775));

    // DOM-units pin check: 600 - 168 - 400 = 32 <= 100 — followed.
    expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
  });

  it('does NOT re-snap while a touch gesture is active, and resumes after it ends', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={idleState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-touch"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      // Seed baseline: user pinned at bottom
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      virtualTranscriptMock.scrollToTail.mockClear();

      // Finger goes down and drags up out of the pin zone (the drag's scroll
      // event refreshes geometry: 600 - 80 - 400 = 120 above the bottom)
      // when a measurement-driven height delta lands.
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      fireEvent.touchMove(scroller, { touches: [{}] });
      setupScroller(scroller, { scrollHeight: 600, scrollTop: 80, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.totalExtentChanged?.(600));
      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();

      // A finger lift outside the pin zone and elapsed time do not release
      // durable reading ownership.
      fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
      act(() => vi.advanceTimersByTime(1300));
      setupScroller(scroller, { scrollHeight: 700, scrollTop: 200, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(700));
      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it('does NOT re-snap within the suppress window after an upward scroll (momentum/wheel)', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={idleState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-momentum"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      // Establish the scroll-direction baseline at scrollTop=100 (the
      // detector compares against the last observed scrollTop).
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      virtualTranscriptMock.scrollToTail.mockClear();

      // Momentum follows a real gesture: finger down + lift (engagement),
      // then the fling's upward scroll events with no finger down.
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
      // scrollTop decreases (upward) — momentum after finger lift, a wheel
      // notch, or a scrollbar drag all look like this.
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 60, clientHeight: 400 });
      fireEvent.scroll(scroller);

      // Height delta lands while still within the pin threshold
      // (oldFromBottom = 500 - 60 - 400 = 40) and within the window — no snap.
      setupScroller(scroller, { scrollHeight: 600, scrollTop: 60, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(600));
      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();

      // Elapsed time cannot reclaim the viewport from the user.
      act(() => vi.advanceTimersByTime(1300));
      setupScroller(scroller, { scrollHeight: 700, scrollTop: 200, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(700));
      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps pinned auto-follow after a tap-only touch during active tail growth', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const subAgentsState: ConversationState = {
        type: 'awaiting_sub_agents',
        pending: [],
        completed_results: [],
      };
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={subAgentsState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-pinned-tap"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      vi.setSystemTime(1000);
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      virtualTranscriptMock.scrollToTail.mockClear();

      vi.setSystemTime(1050);
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1060);
      fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1100);
      setupScroller(scroller, { scrollHeight: 600, scrollTop: 100, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(600));

      expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
      expect(container.querySelector('.jump-to-newest')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps pinned auto-follow after upward scroll returns to bottom before a tap', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const subAgentsState: ConversationState = {
        type: 'awaiting_sub_agents',
        pending: [],
        completed_results: [],
      };
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={subAgentsState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-return-bottom-tap"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      vi.setSystemTime(1000);
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      virtualTranscriptMock.scrollToTail.mockClear();

      vi.setSystemTime(1050);
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 80, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.pinnedChanged?.(true));

      vi.setSystemTime(1100);
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1110);
      fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1150);
      setupScroller(scroller, { scrollHeight: 600, scrollTop: 100, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(600));

      expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
      expect(container.querySelector('.jump-to-newest')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });


  it('does NOT re-snap after a second iOS braking touch with sparse scroll events', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const subAgentsState: ConversationState = {
        type: 'awaiting_sub_agents',
        pending: [],
        completed_results: [],
      };
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={subAgentsState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-ios-brake"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      vi.setSystemTime(1000);
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      virtualTranscriptMock.scrollToTail.mockClear();

      vi.setSystemTime(1050);
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1070);
      fireEvent.touchMove(scroller, { touches: [{}] });
      vi.setSystemTime(1080);
      fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1100);
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 80, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.pinnedChanged?.(false));

      vi.setSystemTime(1800);
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1820);
      fireEvent.touchMove(scroller, { touches: [{}] });
      vi.setSystemTime(1830);
      fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });

      vi.setSystemTime(1900);
      setupScroller(scroller, { scrollHeight: 600, scrollTop: 80, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(600));
      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
      expect(container.querySelector('.jump-to-newest')).not.toBeNull();

      vi.setSystemTime(3101);
      setupScroller(scroller, { scrollHeight: 700, scrollTop: 200, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(700));
      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it('does NOT re-snap after a moved touch before any upward scroll event', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const subAgentsState: ConversationState = {
        type: 'awaiting_sub_agents',
        pending: [],
        completed_results: [],
      };
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={subAgentsState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-touchmove-no-scroll"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      vi.setSystemTime(1000);
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      act(() => virtualTranscriptMock.pinnedChanged?.(false));
      virtualTranscriptMock.scrollToTail.mockClear();

      vi.setSystemTime(1050);
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1060);
      fireEvent.touchMove(scroller, { touches: [{}] });
      vi.setSystemTime(1070);
      fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1100);
      setupScroller(scroller, { scrollHeight: 600, scrollTop: 95, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(600));

      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
      expect(container.querySelector('.jump-to-newest')).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('honors an at-bottom arrival blocked during a moved touch once the touch ends', () => {
    vi.useFakeTimers();
    try {
      const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
      const subAgentsState: ConversationState = {
        type: 'awaiting_sub_agents',
        pending: [],
        completed_results: [],
      };
      const { container } = render(
        withConvContext(
          <MessageList
            streamingRequestId={null}
            messages={historical}
            pendingMessages={[]}
            convState={subAgentsState}
            onRetry={vi.fn()}
            onOpenFile={undefined}
            conversationId="conv-atbottom-during-touchmove"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
        ),
      );

      const scroller = container.querySelector<HTMLElement>('#messages')!;
      vi.setSystemTime(1000);
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      virtualTranscriptMock.scrollToTail.mockClear();

      vi.setSystemTime(1050);
      fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1060);
      fireEvent.touchMove(scroller, { touches: [{}] });
      // The drag leaves the tail and comes back to it. The at-bottom
      // confirmation is blocked while the moved touch owns the viewport…
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 20, clientHeight: 400 });
      fireEvent.scroll(scroller);
      setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
      fireEvent.scroll(scroller);
      act(() => virtualTranscriptMock.pinnedChanged?.(true));
      act(() => virtualTranscriptMock.totalExtentChanged?.(500));
      expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();

      // …but the gesture ending inside the pin zone confirms the tail
      // return: this edge is never re-delivered, so deferring it past the
      // touch would strand the user in reading with a permanent unread chip.
      vi.setSystemTime(1070);
      fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
      vi.setSystemTime(1100);
      setupScroller(scroller, { scrollHeight: 600, scrollTop: 100, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(600));

      expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
      expect(container.querySelector('.jump-to-newest')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });


  it('maps touchcancel after movement to durable reading ownership', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-touchcancel"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(500));
    virtualTranscriptMock.scrollToTail.mockClear();

    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{}] });
    // The gesture leaves the pin zone before cancelling — a cancel inside
    // the zone confirms tail return instead of holding reading ownership.
    act(() => virtualTranscriptMock.pinnedChanged?.(false));
    fireEvent.touchCancel(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
    setupScroller(scroller, { scrollHeight: 600, scrollTop: 95, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(600));

    expect(virtualTranscriptMock.scrollToTail).not.toHaveBeenCalled();
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();
  });

  it('resolves a gesture whose row unmounts before the finger lifts', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-detached-touch-target"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(500));

    // The finger lands on a row, drags up out of the pin zone, then the row
    // is virtualized away while still under the finger.
    const row = document.createElement('div');
    scroller.appendChild(row);
    fireEvent.touchStart(row, { touches: [{ identifier: 7 }], changedTouches: [{ identifier: 7 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 7 }] });
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 20, clientHeight: 400 });
    fireEvent.scroll(scroller);
    act(() => virtualTranscriptMock.totalExtentChanged?.(600));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();
    row.remove();

    // The finger lifts, but its touchend is dispatched at the detached row
    // and reaches no listener anywhere — verified against Chromium, where
    // scroller, document and window all miss it. The gesture cannot resolve
    // at that instant; what must not happen is a permanent wedge, so the
    // next gesture prunes the vanished touch and resolves normally.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 8 }], changedTouches: [{ identifier: 8 }] });
    fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 8 }] });
    setupScroller(scroller, { scrollHeight: 600, scrollTop: 200, clientHeight: 400 });
    fireEvent.scroll(scroller);
    expect(container.querySelector('.jump-to-newest')).toBeNull();
  });

  it('downward scroll does not suppress the pinned re-snap', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-downward"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 50, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(500));
    // Engage so the assertion exercises the pin branch, not the settle rescue.
    fireEvent.wheel(scroller, { deltaY: 50 });
    virtualTranscriptMock.scrollToTail.mockClear();

    // scrollTop increases (downward) — e.g. our own snap or the user heading
    // to the bottom. Must NOT suppress auto-follow.
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 100, clientHeight: 400 });
    fireEvent.scroll(scroller);

    setupScroller(scroller, { scrollHeight: 600, scrollTop: 100, clientHeight: 400 });
    // oldFromBottom = 500 - 100 - 400 = 0 (pinned)
    act(() => virtualTranscriptMock.totalExtentChanged?.(600));
    expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
  });

  it('a programmatic scroll echo in the pin zone does not confirm a tail return', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-programmatic-echo"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    // The user reads 300px above the bottom; streamed growth shows the chip.
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // An anchor-compensation write lands the scroller inside the pin zone.
    // Its echo carries no user intent and must not clear the chip. (The
    // handle captured the mock instance at mount, so mutate it in place.)
    virtualTranscriptMock.isProgrammaticScroll.mockReturnValue(true);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 620, clientHeight: 400 });
    fireEvent.scroll(scroller);
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // Real user movement further into the pin zone confirms the return. It
    // has to actually move: re-firing at the echo's own position is a
    // standstill, and a standstill is not evidence of a tail return.
    virtualTranscriptMock.isProgrammaticScroll.mockReturnValue(false);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 660, clientHeight: 400 });
    fireEvent.scroll(scroller);
    expect(container.querySelector('.jump-to-newest')).toBeNull();
  });

  it('a bottom rubber-band frame that clamps to a standstill does not confirm a tail return', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-rubber-band-standstill"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    // Resting at the exact maximum scroll position, so a rubber-band frame's
    // clamped position equals the last one: nothing moved.
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    fireEvent.scroll(scroller);

    // A moved touch takes ownership and lifts without travelling, which
    // leaves the reader holding a viewport that happens to sit at the tail.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });
    fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });
    virtualTranscriptMock.setTailFollowAllowed.mockClear();

    // iOS keeps emitting scroll frames as the bottom rubber-band relaxes.
    // Their raw scrollTop is past the maximum, so clamping collapses them
    // onto the position already held. Treating a standstill as downward
    // movement would hand the viewport back with no travel behind it.
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 680, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 655, clientHeight: 400 });
    fireEvent.scroll(scroller);

    const grants = virtualTranscriptMock.setTailFollowAllowed.mock.calls.map(([allowed]) => allowed);
    expect(grants.every((allowed) => allowed === false)).toBe(true);
  });

  it('a replacement touch does not inherit evidence from a gesture whose lift was never seen', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-abandoned-gesture"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    // Reading well above the tail, with streamed growth showing the chip.
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // A touch drags toward the tail but stops well short of the return zone,
    // so it earns travel evidence without earning a confirmation.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 500, clientHeight: 400 });
    fireEvent.scroll(scroller);
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // Its row is virtualized away and the finger lifts against a detached
    // node, so no touchend is ever observed. Content then reflows shorter,
    // leaving the viewport inside the return zone without the reader moving.
    setupScroller(scroller, { scrollHeight: 950, scrollTop: 500, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(950));

    // A fresh tap: down and up with no movement. The browser reports only the
    // new finger, so the previous one is gone. Joining that stale interaction
    // would let its travel confirm a return the reader never made.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 2 }], changedTouches: [{ identifier: 2 }] });
    fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 2 }] });

    expect(container.querySelector('.jump-to-newest')).not.toBeNull();
  });

  it('a gesture whose lift was never seen stops blocking confirmations from other input', () => {
    vi.useFakeTimers();
    try {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-stale-gesture-blocks"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // A touch drags, its row is virtualized away, and the lift is never
    // reported. The policy still believes a finger is down.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });

    // The reader finishes the journey on a trackpad and comes to rest at the
    // tail. A held gesture defers confirmation to its own lift — but this one
    // has no lift coming, so deferring means the chip never clears.
    vi.advanceTimersByTime(GESTURE_STALE_MS + 1);
    fireEvent.wheel(scroller, { deltaY: 120 });
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 690, clientHeight: 400 });
    fireEvent.scroll(scroller);

    expect(container.querySelector('.jump-to-newest')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('a top-edge rubber-band return is not travel toward the tail', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-top-rubber-band"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    // A conversation that barely overflows: the whole scrollable range is
    // inside the 100px pin zone, so the top edge is also near the tail.
    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 480, scrollTop: 80, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(480));

    setupScroller(scroller, { scrollHeight: 480, scrollTop: 0, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(500));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // Dragging at the top edge: iOS reports scrollTop past the start of the
    // range, and a measurement lands while it is there.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });
    setupScroller(scroller, { scrollHeight: 500, scrollTop: -30, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(500));

    // The bounce relaxes back to the top. Measured against an out-of-range
    // previous position this reads as movement toward the tail, and the lift
    // would confirm a return the reader never made.
    setupScroller(scroller, { scrollHeight: 500, scrollTop: 0, clientHeight: 400 });
    fireEvent.scroll(scroller);
    fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });

    expect(container.querySelector('.jump-to-newest')).not.toBeNull();
  });

  it('an explicit jump to newest is not blocked by a gesture whose lift was never seen', () => {
    vi.useFakeTimers();
    try {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-jump-stale-gesture"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    const chip = container.querySelector<HTMLElement>('.jump-to-newest')!;
    expect(chip).not.toBeNull();

    // A drag whose row is virtualized away: the lift is never reported.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });
    vi.advanceTimersByTime(GESTURE_STALE_MS + 1);

    // The reader gives up and taps the chip. A moved gesture blocks the
    // pinned callback from confirming, so without abandoning it first the
    // jump lands but ownership never returns — and the next growth brings
    // the chip straight back.
    act(() => { chip.click(); });
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 700, clientHeight: 400 });
    act(() => virtualTranscriptMock.pinnedChanged?.(true));
    setupScroller(scroller, { scrollHeight: 1200, scrollTop: 800, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1200));

    expect(container.querySelector('.jump-to-newest')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('a second finger lifting leaves the remaining one able to signal upward intent', async () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const onLoadOlderMessages = vi.fn();
    virtualTranscriptMock.captureVisibleAnchor.mockReturnValue({ key: 'msg-1', index: 0, offset: 14 });
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-two-finger"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-two-finger', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 2,
    }));
    onLoadOlderMessages.mockClear();

    // Two fingers down, one lifts. The gesture continues, and at the top of
    // loaded history the viewport is clamped — so a downward drag emits no
    // scroll event, and the touch baseline is the only signal left.
    fireEvent.touchStart(scroller, {
      touches: [{ identifier: 1, clientY: 300 }],
      changedTouches: [{ identifier: 1, clientY: 300 }],
    });
    fireEvent.touchStart(scroller, {
      touches: [{ identifier: 1, clientY: 300 }, { identifier: 2, clientY: 320 }],
      changedTouches: [{ identifier: 2, clientY: 320 }],
    });
    // An unrelated finger elsewhere on the page sits ahead of ours in the
    // event's global list, so the baseline cannot be taken positionally.
    fireEvent.touchEnd(scroller, {
      touches: [{ identifier: 7, clientY: 100 }, { identifier: 2, clientY: 320 }],
      changedTouches: [{ identifier: 1, clientY: 300 }],
    });
    fireEvent.touchMove(scroller, {
      touches: [{ identifier: 7, clientY: 100 }, { identifier: 2, clientY: 420 }],
    });

    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalled());
  });

  it('the second of two fingers dragging is upward intent even if the first holds still', async () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const onLoadOlderMessages = vi.fn();
    virtualTranscriptMock.captureVisibleAnchor.mockReturnValue({ key: 'msg-1', index: 0, offset: 14 });
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-two-finger-second"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-two-finger-second', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 2,
    }));
    onLoadOlderMessages.mockClear();

    // Both fingers belong to the transcript. The first never moves; the
    // second drags down. One baseline for the pair can only describe the
    // finger it was taken from, so the drag went unseen.
    fireEvent.touchStart(scroller, {
      touches: [{ identifier: 1, clientY: 300 }],
      changedTouches: [{ identifier: 1, clientY: 300 }],
    });
    fireEvent.touchStart(scroller, {
      touches: [{ identifier: 1, clientY: 300 }, { identifier: 2, clientY: 320 }],
      changedTouches: [{ identifier: 2, clientY: 320 }],
    });
    fireEvent.touchMove(scroller, {
      touches: [{ identifier: 1, clientY: 300 }, { identifier: 2, clientY: 460 }],
    });

    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalled());
  });

  it('a lift is judged by where the viewport actually is, not the last frame reported', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-lift-endpoint"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // The drag carries the viewport into the return zone, which a moved
    // gesture defers rather than confirming.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 620, clientHeight: 400 });
    fireEvent.scroll(scroller);

    // It then travels back up and lifts before iOS delivers another scroll
    // frame. Judging the lift by the last frame reported would confirm a
    // return to a tail the viewport is now 400px away from.
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });

    expect(container.querySelector('.jump-to-newest')).not.toBeNull();
  });

  it('keying downward after a jump takes the viewport over and confirms at the tail', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const listRef = createRef<React.ElementRef<typeof MessageList>>();
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          ref={listRef}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-downward-keys"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    act(() => virtualTranscriptMock.pinnedChanged?.(false));

    // A jump takes the viewport; the reader then keys their own way down to
    // the tail. Only upward keys used to count as taking over, so the jump
    // stayed in its positioning phase and the arrival was refused.
    act(() => listRef.current?.scrollToUnitIndex(0));
    fireEvent.keyDown(scroller, { key: 'PageDown' });
    expect(virtualTranscriptMock.interruptPosition).toHaveBeenCalled();
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    fireEvent.scroll(scroller);

    // Following again, so streamed growth follows the tail instead of
    // raising a chip the reader already keyed past.
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 700, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    expect(container.querySelector('.jump-to-newest')).toBeNull();
  });

  it('a touch elsewhere on the page that prunes the last transcript touch ends the gesture', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-foreign-touchend"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // A transcript drag whose row is virtualized away: its end is never seen.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });

    // An unrelated touch elsewhere on the page ends. The window listener
    // prunes the vanished transcript identifier — leaving ownership empty
    // without ever resolving the gesture the policy still holds.
    fireEvent.touchEnd(document.body, { touches: [], changedTouches: [{ identifier: 9 }] });

    // Scrolling back to the tail must still confirm. Nothing else is coming
    // to notice that the gesture is over.
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 690, clientHeight: 400 });
    fireEvent.wheel(scroller, { deltaY: 120 });
    fireEvent.scroll(scroller);

    expect(container.querySelector('.jump-to-newest')).toBeNull();
  });

  it('space claims the viewport only where nothing else consumes it', async () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const listRef = createRef<React.ElementRef<typeof MessageList>>();
    const onLoadOlderMessages = vi.fn();
    virtualTranscriptMock.captureVisibleAnchor.mockReturnValue({ key: 'msg-1', index: 0, offset: 14 });
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          ref={listRef}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-space-key"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-space-key', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    act(() => virtualTranscriptMock.pinnedChanged?.(false));

    // A jump owns the viewport. Space pressed on something inside a row
    // activates that control rather than paging the transcript, so the
    // command is still the one positioning and nothing should be acquired.
    act(() => listRef.current?.scrollToUnitIndex(2));
    const row = container.querySelector<HTMLElement>('#messages .message')!;
    const control = document.createElement('button');
    row.appendChild(control);
    fireEvent.keyDown(control, { key: ' ' });

    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 2,
    }));

    // The request is scheduled in a microtask, so let it run before
    // concluding it never happened.
    await act(async () => { await Promise.resolve(); });
    expect(onLoadOlderMessages).not.toHaveBeenCalled();

    // The converse: Space on ordinary transcript content is not consumed by
    // anything, so it pages the scroller and does take the viewport over.
    fireEvent.keyDown(row, { key: ' ' });
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 3,
    }));
    await waitFor(() => expect(onLoadOlderMessages).toHaveBeenCalledTimes(1));
  });

function requiredTouchScroller(container: HTMLElement): HTMLDivElement {
  const element = container.querySelector('#messages');
  if (!(element instanceof HTMLDivElement)) throw new Error('Missing transcript div scroller');
  return element;
}

function requiredTouchEvidence<T>(value: T | undefined, label: string): T {
  if (value === undefined) throw new Error('Missing touch regression evidence: ' + label);
  return value;
}

// Insert inside MessageList.test.tsx's describe; add namespace import of
// '../conversation/scrollMachine' as scrollPolicy. These test the real component
// and reducer, but invoke captured native callbacks with explicit event models.
// They do not establish trusted browser delivery; the existing host owns that proof.
for (const stopType of ['touchend', 'touchcancel'] as const) {
  it(`retains detached ${stopType} through same-scroller ref churn after evidence expiry`, () => {
    vi.useFakeTimers();
    const registrations: Array<{ target: EventTarget; type: string; listener: EventListener }> = [];
    const original = HTMLElement.prototype.addEventListener;
    const add = vi.spyOn(HTMLElement.prototype, 'addEventListener').mockImplementation(function (this: HTMLElement, type, listener, options) {
      if (typeof listener === 'function') registrations.push({ target: this, type, listener });
      return original.call(this, type, listener, options);
    });
    const reducer = vi.spyOn(scrollPolicy, 'reduceScrollMachine');
    try {
      const view = render(withConvContext(<MessageList
        messages={[makeMessage(1, 'user')]} pendingMessages={[]} streamingRequestId={null}
        convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
        onRetry={vi.fn()} onOpenFile={undefined} conversationId="retained-target"
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}
      />));
      const scroller = requiredTouchScroller(view.container);
      setupScroller(scroller, { scrollHeight: 1000, scrollTop: 100, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
      const target = document.createElement('p'); scroller.append(target);
      const touch = { identifier: 7, clientY: 100, target };
      const start = { isTrusted: true, target, touches: [touch], changedTouches: [touch],
        composedPath: () => [target, scroller, document, window] } as unknown as TouchEvent;
      const startCallback = registrations.findLast(x => x.target === scroller && x.type === 'touchstart')!.listener;
      act(() => startCallback(start));
      fireEvent.touchMove(scroller, { touches: [touch] });
      const stopCallback = registrations.findLast(x => x.target === target && x.type === stopType)!.listener;
      target.remove();
      act(() => {
        vi.advanceTimersByTime(GESTURE_STALE_MS + 100);
        virtualTranscriptMock.rebindScroller?.(null);
        virtualTranscriptMock.rebindScroller?.(scroller);
      });
      const receiptCount = () => reducer.mock.calls.filter(([, event]) => event.type === (stopType === 'touchend' ? 'touchEnded' : 'touchCancelled')).length;
      const count = receiptCount();
      const end = { type: stopType, isTrusted: true, target, touches: [], changedTouches: [touch] } as unknown as TouchEvent;
      act(() => stopCallback({ ...end, touches: [touch], changedTouches: [{ ...touch, identifier: 99 }] } as unknown as TouchEvent));
      act(() => stopCallback({ ...end, isTrusted: false } as unknown as TouchEvent));
      expect(receiptCount()).toBe(count);
      act(() => { stopCallback(end); stopCallback(end); });
      expect(receiptCount()).toBe(count + 1);
      const result = reducer.mock.results.findLast((_, i) => requiredTouchEvidence(reducer.mock.calls[i], 'matching reducer call')[1].type === (stopType === 'touchend' ? 'touchEnded' : 'touchCancelled'))!.value;
      expect(result.state).toMatchObject({ follow: { kind: 'reading' }, gesture: { kind: 'idle' } });
      expect(result.effects).toEqual([]);
      view.unmount();
      act(() => stopCallback(end));
      expect(receiptCount()).toBe(count + 1);
    } finally { reducer.mockRestore(); add.mockRestore(); vi.useRealTimers(); }
  });
}

it('unmount releases an outstanding original target before any end', () => {
  const registrations: Array<{ target: EventTarget; type: string; listener: EventListener }> = [];
  const original = HTMLElement.prototype.addEventListener;
  const add = vi.spyOn(HTMLElement.prototype, 'addEventListener').mockImplementation(function (this: HTMLElement, type, listener, options) {
    if (typeof listener === 'function') registrations.push({ target: this, type, listener });
    return original.call(this, type, listener, options);
  });
  const reducer = vi.spyOn(scrollPolicy, 'reduceScrollMachine');
  try {
    const view = render(withConvContext(<MessageList
      messages={[makeMessage(1, 'user')]} pendingMessages={[]} streamingRequestId={null}
      convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
      onRetry={vi.fn()} onOpenFile={undefined} conversationId="retained-unmount"
      transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}
    />));
    const scroller = requiredTouchScroller(view.container);
    const target = document.createElement('p'); scroller.append(target);
    const remove = vi.spyOn(target, 'removeEventListener');
    const touch = { identifier: 7, target };
    act(() => registrations.findLast(x => x.target === scroller && x.type === 'touchstart')!.listener({
      isTrusted: true, target, touches: [touch], changedTouches: [touch], composedPath: () => [target, scroller],
    } as unknown as TouchEvent));
    const end = registrations.findLast(x => x.target === target && x.type === 'touchend')!.listener;
    view.unmount();
    expect(remove.mock.calls.map(([type]) => type)).toEqual(['touchend', 'touchcancel']);
    const count = reducer.mock.calls.length;
    end({ type: 'touchend', isTrusted: true, target, touches: [], changedTouches: [touch] } as unknown as TouchEvent);
    expect(reducer.mock.calls).toHaveLength(count);
  } finally { reducer.mockRestore(); add.mockRestore(); }
});

for (const scenario of ['owner-roundtrip', 'recycled-id', 'two-targets', 'two-target-batch', 'untrusted-start', 'live-list-prune', 'scroller-retirement', 'scroller-replacement', 'install-failure'] as const) {
  it(`component retained touch admission: ${scenario}`, async () => {
    const registrations: Array<{ target: EventTarget; type: string; listener: EventListener }> = [];
    let failingTarget: EventTarget | null = null;
    let injectedFailures = 0;
    const original = HTMLElement.prototype.addEventListener;
    const add = vi.spyOn(HTMLElement.prototype, 'addEventListener').mockImplementation(function (this: HTMLElement, type, listener, options) {
      if (this === failingTarget && type === 'touchcancel') {
        injectedFailures++;
        throw new Error('install');
      }
      if (typeof listener === 'function') registrations.push({ target: this, type, listener });
      return original.call(this, type, listener, options);
    });
    const reducer = vi.spyOn(scrollPolicy, 'reduceScrollMachine');
    try {
      const content = (conversationId: string) => withConvContext(<MessageList
        conversationId={conversationId} messages={[makeMessage(1, 'user')]}
        streamingRequestId={null} pendingMessages={[]} onRetry={vi.fn()} onOpenFile={undefined}
        convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}
      />);
      const view = render(content('A'));
      let scroller = requiredTouchScroller(view.container);
      setupScroller(scroller, { scrollHeight: 1000, scrollTop: 100, clientHeight: 400 });
      act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
      const first = document.createElement('p'), second = document.createElement('p');
      scroller.append(first, second);
      const one = { identifier: 1, clientY: 100, target: first };
      const two = { identifier: 2, clientY: 100, target: second };
      const start = (target: HTMLElement, changed: typeof one[], live: typeof one[], trusted = true) => {
        const callback = registrations.findLast(x => x.target === scroller && x.type === 'touchstart')!.listener;
        act(() => callback({ isTrusted: trusted, target, changedTouches: changed, touches: live,
          composedPath: () => [target, scroller] } as unknown as TouchEvent));
      };
      const receipt = (target: HTMLElement, changed: typeof one[], live: typeof one[] = []) => ({
        type: 'touchend', isTrusted: true, target, changedTouches: changed, touches: live,
      }) as unknown as TouchEvent;
      const count = () => reducer.mock.calls.filter(([, e]) => e.type === 'touchEnded').length;
      start(first, [one], [one]);
      const old = registrations.findLast(x => x.target === first && x.type === 'touchend')!.listener;
      if (scenario === 'owner-roundtrip') {
        virtualTranscriptMock.churnDuringLayout = true;
        view.rerender(content('B')); view.rerender(content('A'));
        virtualTranscriptMock.churnDuringLayout = false;
        const before = count(); act(() => old(receipt(first, [one]))); expect(count()).toBe(before);
        const retiredScroller = scroller;
        scroller = requiredTouchScroller(view.container);
        expect(scroller).not.toBe(retiredScroller);
        expect(scroller.isConnected).toBe(true);
        expect(retiredScroller.isConnected).toBe(false);
        setupScroller(scroller, { scrollHeight: 1000, scrollTop: 100, clientHeight: 400 });
        scroller.append(first);
        const priorRegistrations = registrations.filter(x => x.target === first && x.type === 'touchend').length;
        start(first, [one], [one]);
        expect(registrations.filter(x => x.target === first && x.type === 'touchend')).toHaveLength(priorRegistrations + 1);
        const fresh = registrations.findLast(x => x.target === first && x.type === 'touchend')!.listener;
        act(() => { virtualTranscriptMock.rebindScroller?.(null); virtualTranscriptMock.rebindScroller?.(scroller); });
        act(() => fresh(receipt(first, [one]))); expect(count()).toBe(before + 1);
      } else if (scenario === 'recycled-id') {
        start(first, [one], [one]);
        const fresh = registrations.findLast(x => x.target === first && x.type === 'touchend')!.listener;
        const before = count(); act(() => old(receipt(first, [one]))); expect(count()).toBe(before);
        act(() => fresh(receipt(first, [one]))); expect(count()).toBe(before + 1);
      } else if (scenario === 'scroller-retirement') {
        const remove = vi.spyOn(first, 'removeEventListener');
        await act(async () => {
          virtualTranscriptMock.rebindScroller?.(null);
          await new Promise<void>(resolve => queueMicrotask(resolve));
        });
        expect(remove).toHaveBeenCalledTimes(2);
        const before = count(); act(() => old(receipt(first, [one]))); expect(count()).toBe(before);
      } else if (scenario === 'scroller-replacement') {
        const replacement = document.createElement('div');
        const before = count();
        act(() => virtualTranscriptMock.rebindScroller?.(replacement));
        act(() => old(receipt(first, [one]))); expect(count()).toBe(before);
      } else if (scenario === 'install-failure') {
        failingTarget = second;
        const remove = vi.spyOn(second, 'removeEventListener');
        const log = vi.spyOn(console, 'error').mockImplementation(() => {});
        try {
          const beforeStarts = reducer.mock.calls.filter(([, e]) => e.type === 'touchStarted').length;
          start(second, [two], [one, two]);
          expect(reducer.mock.calls.filter(([, e]) => e.type === 'touchStarted')).toHaveLength(beforeStarts + 1);
          expect(injectedFailures).toBe(1);
          expect(log).toHaveBeenCalledWith('owned-touch listener installation failed', expect.objectContaining({ identifier: 2 }));
          expect(remove.mock.calls.map(([type]) => type)).toEqual(['touchend', 'touchcancel']);
          const installedThenRolledBack = registrations.findLast(x => x.target === second && x.type === 'touchend')!.listener;
          const preEnd = count();
          act(() => installedThenRolledBack(receipt(second, [two], [one])));
          expect(count()).toBe(preEnd);
          act(() => { virtualTranscriptMock.rebindScroller?.(null); virtualTranscriptMock.rebindScroller?.(scroller); });
          first.remove();
          const before = count();
          act(() => old(receipt(first, [one], [two])));
          expect(count()).toBe(before + 1);
          const firstResultIndex = reducer.mock.calls.findLastIndex(([, e]) => e.type === 'touchEnded');
          expect(requiredTouchEvidence(reducer.mock.calls[firstResultIndex], 'first end call')[1]).toMatchObject({ remainingTouches: 1 });
          expect(requiredTouchEvidence(reducer.mock.results[firstResultIndex], 'first end result').value.state.gesture.kind).toBe('touch');
          const secondEnd = registrations.findLast(x => x.target === scroller && x.type === 'touchend')!.listener;
          act(() => secondEnd(receipt(second, [{ ...two, identifier: 99 }], [two])));
          expect(count()).toBe(before + 1);
          act(() => secondEnd(receipt(second, [two])));
          expect(count()).toBe(before + 2);
          expect(reducer.mock.calls.findLast(([, e]) => e.type === 'touchEnded')![1]).toMatchObject({ remainingTouches: 0 });
          view.rerender(content('B')); view.rerender(content('A'));
          act(() => { old(receipt(first, [one])); secondEnd(receipt(second, [two])); });
          expect(count()).toBe(before + 2);
        } finally { failingTarget = null; remove.mockRestore(); log.mockRestore(); }
      } else if (scenario === 'two-targets' || scenario === 'two-target-batch') {
        start(second, [two], [one, two]);
        const other = registrations.findLast(x => x.target === second && x.type === 'touchend')!.listener;
        act(() => { virtualTranscriptMock.rebindScroller?.(null); virtualTranscriptMock.rebindScroller?.(scroller); });
        first.remove(); second.remove();
        const before = count();
        if (scenario === 'two-target-batch') {
          const batch = receipt(first, [one, two]);
          act(() => { old(batch); other(batch); });
          expect(count()).toBe(before + 1);
          expect(reducer.mock.calls.findLast(([, e]) => e.type === 'touchEnded')![1]).toMatchObject({ remainingTouches: 0 });
          view.unmount();
          return;
        }
        const foreignFirst = receipt(second, [two], [one]);
        act(() => old(foreignFirst)); expect(count()).toBe(before);
        act(() => other(foreignFirst)); expect(count()).toBe(before + 1);
        const firstReceipt = reducer.mock.calls.findLast(([, e]) => e.type === 'touchEnded')![1];
        expect(firstReceipt).toMatchObject({ remainingTouches: 1 });
        act(() => old(receipt(first, [one]))); expect(count()).toBe(before + 2);
      } else if (scenario === 'untrusted-start') {
        start(second, [two], [two], false);
        const before = count(); act(() => old(receipt(first, [one]))); expect(count()).toBe(before + 1);
      } else {
        start(second, [two], [two]);
        const before = count(); act(() => old(receipt(first, [one]))); expect(count()).toBe(before);
      }
      view.unmount();
    } finally { virtualTranscriptMock.churnDuringLayout = false; reducer.mockRestore(); add.mockRestore(); }
  });
}

  it('an unobservable lift stops withholding tail-follow once its bound expires', () => {
    vi.useFakeTimers();
    try {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-stale-bound-expiry"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    // A drag whose row is virtualized away: the lift is never reported, and
    // the reader then simply stops touching the screen.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });
    virtualTranscriptMock.setTailFollowAllowed.mockClear();

    // Nothing else happens. The bound has to expire on its own — otherwise
    // the gesture stands forever and streamed content keeps arriving against
    // an interaction that ended.
    act(() => { vi.advanceTimersByTime(GESTURE_STALE_MS + 100); });

    // The viewport comes to rest at the tail under its own momentum. With the
    // gesture gone this is an idle arrival, so it confirms.
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.pinnedChanged?.(true));

    const grants = virtualTranscriptMock.setTailFollowAllowed.mock.calls.map(([allowed]) => allowed);
    expect(grants).toContain(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a recycled touch identifier does not extend the interaction it replaced', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-recycled-identifier"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // A drag that travels toward the tail, then loses its lift to a detached
    // node. Its evidence is still held by the policy.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 1 }] });
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 690, clientHeight: 400 });
    fireEvent.scroll(scroller);

    // Safari hands the same identifier to the next touch, immediately — too
    // soon for the staleness bound to have any opinion. A touch that is down
    // cannot start again, so this is the platform telling us the first one
    // ended; a stationary tap must not inherit its travel and confirm.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchEnd(scroller, { touches: [], changedTouches: [{ identifier: 1 }] });

    expect(container.querySelector('.jump-to-newest')).not.toBeNull();
  });

  it('keeps a still-down co-touch owned when a recycled identifier resets the gesture', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-recycled-cotouch"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 600, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));

    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 300, clientHeight: 400 });
    fireEvent.scroll(scroller);
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 300, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1100));
    expect(container.querySelector('.jump-to-newest')).not.toBeNull();

    // Two fingers on the transcript. The first loses its lift to a detached
    // node; the second stays down throughout.
    fireEvent.touchStart(scroller, { touches: [{ identifier: 1 }], changedTouches: [{ identifier: 1 }] });
    fireEvent.touchStart(scroller, {
      touches: [{ identifier: 1 }, { identifier: 2 }],
      changedTouches: [{ identifier: 2 }],
    });

    // Safari recycles identifier 1 for a new finger. Resetting the gesture
    // must discard the ended touch's evidence without disowning finger 2,
    // which is still down and still holding the viewport.
    fireEvent.touchStart(scroller, {
      touches: [{ identifier: 2 }, { identifier: 1 }],
      changedTouches: [{ identifier: 1 }],
    });
    fireEvent.touchMove(scroller, { touches: [{ identifier: 2 }, { identifier: 1 }] });
    setupScroller(scroller, { scrollHeight: 1100, scrollTop: 690, clientHeight: 400 });
    fireEvent.scroll(scroller);

    // The replacement lifts having travelled toward the tail, but finger 2 is
    // still down, so the gesture is not over and nothing may confirm on it.
    fireEvent.touchEnd(scroller, { touches: [{ identifier: 2 }], changedTouches: [{ identifier: 1 }] });

    expect(container.querySelector('.jump-to-newest')).not.toBeNull();
  });

  it('a key that reaches only the body does not claim the viewport', async () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const listRef = createRef<React.ElementRef<typeof MessageList>>();
    const onLoadOlderMessages = vi.fn();
    virtualTranscriptMock.captureVisibleAnchor.mockReturnValue({ key: 'msg-1', index: 0, offset: 14 });
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          ref={listRef}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-body-key"
          hasOlderMessages
          onLoadOlderMessages={onLoadOlderMessages}
          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-body-key', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    setupScroller(scroller, { scrollHeight: 1000, scrollTop: 0, clientHeight: 400 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(1000));
    act(() => virtualTranscriptMock.pinnedChanged?.(false));
    act(() => listRef.current?.scrollToUnitIndex(2));

    // The chat route locks its ancestors' overflow, so a key delivered with
    // the body as target scrolls nothing. Claiming the viewport for it would
    // cancel the jump still positioning and acquire history the reader never
    // scrolled toward.
    fireEvent.keyDown(document.body, { key: 'PageDown' });
    act(() => virtualTranscriptMock.rangeChanged?.({
      renderedRange: { startIndex: 0, endIndex: 2 },
      visibleRange: { startIndex: 0, endIndex: 1 },
      viewportTop: 0,
      layoutRevision: 2,
    }));

    await act(async () => { await Promise.resolve(); });
    expect(onLoadOlderMessages).not.toHaveBeenCalled();
  });

  it('re-snaps when viewport shrinks while pinned', () => {
    const historical = Array.from({ length: 5 }, (_, i) => makeMessage(i + 1, 'user'));
    const { container } = render(
      withConvContext(
        <MessageList
          streamingRequestId={null}
          messages={historical}
          pendingMessages={[]}
          convState={idleState}
          onRetry={vi.fn()}
          onOpenFile={undefined}
          conversationId="conv-shrink"

          transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-under-test', generation: 1, transcriptGeneration: 1 } }}/>,
      ),
    );

    const scroller = container.querySelector<HTMLElement>('#messages')!;
    // Seed baseline: user at bottom with tall viewport
    setupScroller(scroller, { scrollHeight: 800, scrollTop: 100, clientHeight: 700 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(800));
    // oldFromBottom = 800 - 100 - 700 = 0 (pinned)
    // Engage (downward wheel) so the assertion exercises the pin branch,
    // not the pre-engagement settle rescue.
    fireEvent.wheel(scroller, { deltaY: 50 });

    // Clear so we only observe subsequent calls
    virtualTranscriptMock.scrollToTail.mockClear();

    // Viewport shrinks from 700 to 500 (200px shrink > 100px threshold)
    // Without viewport-shrink handling, oldFromBottom = 800 - 100 - 500 = 200 > 100
    // With shrink handling, uses prevClientHeight (700): oldFromBottom = 800 - 100 - 700 = 0 <= 100
    setupScroller(scroller, { scrollHeight: 800, scrollTop: 100, clientHeight: 500 });
    act(() => virtualTranscriptMock.totalExtentChanged?.(800));

    expect(virtualTranscriptMock.scrollToTail).toHaveBeenCalled();
  });
});




it('find navigation searches the canonical patch display diff and carries its typed reveal target', async () => {
  const diff = '--- a/src/foo.ts\n+++ b/src/foo.ts\n@@ -1 +1 @@\n-old value\n+canonical patch token';
  const messages: Message[] = [
    {
      ...makeMessage(1, 'agent'),
      message_id: 'agent-patch',
      content: [{
        type: 'tool_use',
        id: 'tool-patch-1',
        name: 'patch',
        display: 'patch src/foo.ts',
        input: { path: 'src/foo.ts', patches: [{ operation: 'replace', oldText: 'old value', newText: 'canonical patch token' }] },
      }],
    },
    {
      ...makeMessage(2, 'tool'),
      content: { tool_use_id: 'tool-patch-1', result: 'Patch applied successfully' },
      display_data: { diff },
    },
  ];

  render(withConvContext(
    <MessageList
      streamingRequestId={null}
      messages={messages}
      pendingMessages={[]}
      convState={idleState}
      onRetry={vi.fn()}
      onOpenFile={undefined}
      conversationId="conv-find-patch"
      transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-patch', generation: 1, transcriptGeneration: 1 } }}
    />,
  ));

  fireEvent.keyDown(window, { key: 'f', metaKey: true });
  const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
  fireEvent.change(input, { target: { value: 'canonical patch token' } });
  fireEvent.click(screen.getByRole('button', { name: 'Next' }));

  await waitFor(() => {
    const call = [...agentMessageProps].reverse().find((entry) => entry.revealRequest?.revealTarget.kind === 'tool-result-patch');
    expect(call).toBeTruthy();
  });
  const renderedAgent = [...agentMessageProps].reverse().find((entry) => entry.revealRequest?.revealTarget.kind === 'tool-result-patch');
  expect(renderedAgent?.message.message_id).toBe('agent-patch');
  expect(renderedAgent?.revealRequest?.revealTarget).toMatchObject({ toolUseId: 'tool-patch-1', fragmentId: 'patch-diff' });
  expect(renderedAgent?.activeHighlight?.fragmentId).toBe('patch-diff');
  expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalled();
});

it('find navigation carries read_file fragment reveal target for offscreen navigation', async () => {
  const messages: Message[] = [
    {
      ...makeMessage(1, 'agent'),
      message_id: 'agent-read-file',
      content: [{
        type: 'tool_use',
        id: 'tool-read-1',
        name: 'read_file',
        display: 'read src/foo.ts',
        input: { path: 'src/foo.ts', offset: 7, limit: 2 },
      }],
    },
    {
      ...makeMessage(2, 'tool'),
      content: { tool_use_id: 'tool-read-1', result: '     7\tconst alpha = 1;\n     8\tsecond alpha line' },
    },
  ];

  render(withConvContext(
    <MessageList
      streamingRequestId={null}
      messages={messages}
      pendingMessages={[]}
      convState={idleState}
      onRetry={vi.fn()}
      onOpenFile={undefined}
      conversationId="conv-find-read-file"
      transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-read-file', generation: 1, transcriptGeneration: 1 } }}
    />,
  ));

  fireEvent.keyDown(window, { key: 'f', metaKey: true });
  const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
  fireEvent.change(input, { target: { value: 'second alpha' } });
  fireEvent.click(screen.getByRole('button', { name: 'Next' }));

  await waitFor(() => {
    const call = [...agentMessageProps].reverse().find((entry) => entry.revealRequest?.revealTarget.kind === 'tool-result-read-file');
    expect(call).toBeTruthy();
  });
  const renderedAgent = [...agentMessageProps].reverse().find((entry) => entry.revealRequest?.revealTarget.kind === 'tool-result-read-file');
  expect(renderedAgent?.message.message_id).toBe('agent-read-file');
  expect(renderedAgent?.revealRequest?.revealTarget).toMatchObject({ toolUseId: 'tool-read-1', lineNumber: 8 });
  const expectedFragmentId = buildReadFileOutputProjection(
    '     7\tconst alpha = 1;\n     8\tsecond alpha line',
    { path: 'src/foo.ts', offset: 7, limit: 2 },
  ).fragments.find((fragment) => fragment.kind === 'line' && fragment.display.lineNumber === 8)?.fragmentId;
  expect(renderedAgent?.activeHighlight?.fragmentId).toBe(expectedFragmentId);
  expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalled();
});

it('find navigation carries keyword_search fragment reveal target for offscreen navigation', async () => {
  const messages: Message[] = [
    {
      ...makeMessage(1, 'agent'),
      message_id: 'agent-keyword-search',
      content: [{
        type: 'tool_use',
        id: 'tool-keyword-1',
        name: 'keyword_search',
        display: 'keyword search alpha',
        input: { query: 'alpha', search_terms: ['alpha'] },
      }],
    },
    {
      ...makeMessage(2, 'tool'),
      content: { tool_use_id: 'tool-keyword-1', result: '/abs/path/to/bar.rs: helper utilities for alpha' },
    },
  ];

  render(withConvContext(
    <MessageList
      streamingRequestId={null}
      messages={messages}
      pendingMessages={[]}
      convState={idleState}
      onRetry={vi.fn()}
      onOpenFile={undefined}
      conversationId="conv-find-keyword-search"
      transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-keyword-search', generation: 1, transcriptGeneration: 1 } }}
    />,
  ));

  fireEvent.keyDown(window, { key: 'f', metaKey: true });
  const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
  fireEvent.change(input, { target: { value: 'helper utilities' } });

  await waitFor(() => {
    const call = agentMessageProps.at(-1);
    expect(call).toBeTruthy();
  });
  const renderedAgent = agentMessageProps.at(-1);
  expect(renderedAgent?.message.message_id).toBe('agent-keyword-search');
  expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalled();
});

it('find navigation carries search fragment reveal target for offscreen navigation', async () => {
  const messages: Message[] = [
    {
      ...makeMessage(1, 'agent'),
      message_id: 'agent-search',
      content: [{
        type: 'tool_use',
        id: 'tool-search-1',
        name: 'search',
        display: 'search alpha',
        input: { pattern: 'alpha', path: 'src' },
      }],
    },
    {
      ...makeMessage(2, 'tool'),
      content: { tool_use_id: 'tool-search-1', result: 'src/foo.rs:34: helper utilities for alpha' },
    },
  ];

  render(withConvContext(
    <MessageList
      streamingRequestId={null}
      messages={messages}
      pendingMessages={[]}
      convState={idleState}
      onRetry={vi.fn()}
      onOpenFile={undefined}
      conversationId="conv-find-search"
      transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-search', generation: 1, transcriptGeneration: 1 } }}
    />,
  ));

  fireEvent.keyDown(window, { key: 'f', metaKey: true });
  const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
  fireEvent.change(input, { target: { value: 'helper utilities' } });

  await waitFor(() => {
    const call = agentMessageProps.at(-1);
    expect(call).toBeTruthy();
  });
  const renderedAgent = agentMessageProps.at(-1);
  expect(renderedAgent?.message.message_id).toBe('agent-search');
  expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalled();
});

it('find navigation requests reveal for compact hidden assistant second-line matches', async () => {
  const messages: Message[] = [
    { ...makeMessage(1, 'agent'), message_id: 'agent-hidden', content: [{ type: 'text', text: 'first line\nhidden second line alpha target' }] },
  ];

  render(withConvContext(
    <MessageList
      streamingRequestId={null}
      messages={messages}
      pendingMessages={[]}
      convState={idleState}
      onRetry={vi.fn()}
      onOpenFile={undefined}
      conversationId="conv-find-reveal"
      transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-find-reveal', generation: 1, transcriptGeneration: 1 } }}
    />,
  ));

  fireEvent.keyDown(window, { key: 'f', metaKey: true });
  const input = await screen.findByRole('textbox', { name: 'Find in viewer' });
  fireEvent.change(input, { target: { value: 'alpha target' } });

  await waitFor(() => {
    const highlighted = document.querySelector('[data-highlight-fragment="agent-text-0"]');
    expect(highlighted).not.toBeNull();
  });
  expect(virtualTranscriptMock.scrollToIndex).toHaveBeenCalled();
});

describe('find navigation intent across finalization', () => {
  it.each(['settled', 'pending', 'unrelated', 'superseded', 'closed', 'reset'] as const)('preserves only unfinished current intent across projection refresh: %s', (mode) => {
    vi.useFakeTimers();
    const scrolling = vi.spyOn(HTMLElement.prototype, 'scrollIntoView');
    try {
      const store = new ConversationStore();
      const slug = 'find-finalization';
      const text = 'Intro\n\n## alpha\n\nalpha end';
      store.dispatch(slug, { type: 'sse_state_change', sequenceId: 1, phase: { type: 'llm_requesting', attempt: 1 }, stateUpdatedAt: Date.now() });
      store.dispatch(slug, { type: 'sse_token', sequenceId: 2, requestId: 'final-request', delta: text });
      const historical = { ...makeMessage(1, 'agent'), content: [{ type: 'text', text: 'intro' }, { type: 'text', text: 'alpha historical lower fragment' }] } as Message;
      const final = { ...makeMessage(2, 'agent'), message_id: 'final-request', content: [{ type: 'text', text }] } as Message;
      const view = (done: boolean, conversationId = slug) => (
        <ConversationContext.Provider value={store}>
          <MemoryRouter><FocusScopeProvider>
            <MessageList slug={slug} conversationId={conversationId}
              messages={done ? [historical, final] : [historical]} pendingMessages={[]}
              streamingRequestId={done ? null : 'final-request'}
              convState={done ? idleState : { type: 'llm_requesting', attempt: 1 }}
              onRetry={vi.fn()} onOpenFile={undefined}
              transcriptPositioning={{ kind: 'idle', view: { conversationId, generation: 1, transcriptGeneration: 1 } }} />
          </FocusScopeProvider></MemoryRouter>
        </ConversationContext.Provider>
      );
      const { rerender, unmount } = render(view(false));
      fireEvent.keyDown(window, { key: 'f', metaKey: true });
      fireEvent.change(screen.getByRole('textbox', { name: 'Find in viewer' }), { target: { value: 'alpha' } });
      fireEvent.click(screen.getByRole('button', { name: 'Next' }));
      expect(screen.getByText('2 of 3')).toBeInTheDocument();
      if (mode === 'unrelated' || mode === 'superseded') {
        fireEvent.click(screen.getByRole('button', { name: 'Previous' }));
        expect(screen.getByText('1 of 3')).toBeInTheDocument();
      }
      if (mode === 'settled') act(() => vi.advanceTimersByTime(6000));
      if (mode === 'closed') fireEvent.keyDown(screen.getByRole('textbox', { name: 'Find in viewer' }), { key: 'Escape' });
      if (mode === 'reset') rerender(view(false, 'other-conversation'));
      virtualTranscriptMock.scrollToIndex.mockClear();
      scrolling.mockClear();
      if (mode === 'unrelated') {
        act(() => store.dispatch(slug, { type: 'sse_token', sequenceId: 3, requestId: 'final-request', delta: ' unrelated token' }));
        expect(store.getSnapshot(slug).streamingBuffer?.text).toContain('unrelated token');
      } else {
        rerender(view(true, mode === 'reset' ? 'other-conversation' : slug));
      }
      // The AgentMessage test double omits its text-fragment DOM; provide the
      // physical lower-fragment target so row-only scrolling cannot pass.
      const currentFragment = document.createElement('div');
      const historicalIntent = mode === 'unrelated' || mode === 'superseded';
      currentFragment.dataset['fragmentId'] = historicalIntent ? 'agent-text-1' : 'agent-text-0';
      document.querySelector(`.message.agent[data-sequence-id="${historicalIntent ? 1 : 2}"]`)?.append(currentFragment);
      act(() => vi.advanceTimersByTime(1000));
      expect(virtualTranscriptMock.scrollToIndex).not.toHaveBeenCalled();
      if (mode === 'pending' || historicalIntent) {
        expect(scrolling.mock.contexts).toContain(currentFragment);
        expect(agentMessageProps.some((entry) => entry.revealRequest?.fragmentId === currentFragment.dataset['fragmentId'])).toBe(true);
        if (historicalIntent) {
          expect(scrolling.mock.contexts.every((element) => element instanceof Element && !element.closest('[data-sequence-id="2"]'))).toBe(true);
        }
        scrolling.mockClear();
        rerender(view(mode !== 'unrelated'));
        act(() => vi.advanceTimersByTime(1000));
        expect(scrolling).not.toHaveBeenCalled();
      } else {
        expect(scrolling).not.toHaveBeenCalled();
      }
      if (mode === 'settled' || mode === 'pending') {
        expect(screen.getByText('2 of 3')).toBeInTheDocument();
        fireEvent.click(screen.getByRole('button', { name: 'Next' }));
        expect(screen.getByText('3 of 3')).toBeInTheDocument();
        expect(virtualTranscriptMock.scrollToIndex).toHaveBeenLastCalledWith(1, 'start');
        expect(agentMessageProps.some((entry) => entry.revealRequest?.fragmentId === 'agent-text-0')).toBe(true);
        act(() => vi.advanceTimersByTime(600));
        expect(scrolling).toHaveBeenCalledWith({ block: 'center' });
        const activeOccurrence = document.createElement('mark');
        activeOccurrence.dataset['viewerFindActiveTarget'] = 'active-occurrence';
        activeOccurrence.textContent = 'alpha';
        currentFragment.append(activeOccurrence);
        scrolling.mockClear();
        fireEvent.click(screen.getByRole('button', { name: 'Previous' }));
        expect(screen.getByText('2 of 3')).toBeInTheDocument();
        act(() => vi.advanceTimersByTime(600));
        expect(scrolling.mock.contexts).toContain(activeOccurrence);
        expect(scrolling.mock.contexts).not.toContain(currentFragment);
      }
      unmount();
    } finally {
      scrolling.mockRestore();
      vi.useRealTimers();
    }
  });
});
