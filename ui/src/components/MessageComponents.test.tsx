import { getToolActivity } from '../conversation/toolActivity';
import { bashLaunchOutcomes, bashLaunchReleaseUnknown } from '../testFixtures/bashLaunchOutcomes';
import { SvgArtifactAccessContext } from '../contexts/SvgArtifactAccessContext';
import mermaid from 'mermaid';
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { fireEvent, render, screen, waitFor, act, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { SubAgentTranscript, SubAgentStatus, AgentMessage, SendConversationMessageView, ToolOnlyAgentTurnGroup, ToolUseBlock, UnwatchResultView, UserMessage, QueuedUserMessage, TerminalToolResultHighlight, WatchingResultView } from './MessageComponents';
import { readReactionSelection } from './inlineReactionSelection';
import { FilePathContextMenu } from './FilePathContextMenu';
import { MessageContextMenu, OPEN_MESSAGE_VIEWER_EVENT } from './MessageContextMenu';
import { StreamingMessageView } from './StreamingMessage';
import { api, ConflictError, type ContentBlock, type ConversationState, type InputOrigin, type Message, type ForkProposalSummary } from '../api';
import { copyToClipboard } from '../utils/clipboard';
import { ForkProposalsProvider, useForkProposals } from '../contexts/ForkProposalsContext';
import { ForkProposalReview } from './ForkProposalReview';
import { createInitialAtom } from '../conversation/atom';
import { buildRenderUnits } from '../conversation/renderUnits';
import { buildAgentTextFragments, buildReadFileOutputProjection } from './viewer-find/searchProjections';

describe('subscription event UserMessage branch', () => {
  it('keeps original message identity and diagnostic text while rendering a compact fallback', () => {
    const message: Message = {
      message_id: 'event-message', sequence_id: 401, conversation_id: 'global', message_type: 'user',
      origin: { kind: 'subscription_event', event_id: 'event-401' }, event_presentation: null,
      content: { text: 'Original provider diagnostic: task complete is only text.' }, created_at: '2026-10-12T00:00:00Z',
    };
    const { container, rerender } = render(<MemoryRouter><UserMessage message={message} /></MemoryRouter>);
    expect(container.querySelector('#message-event-message')).toHaveAttribute('data-sequence-id', '401');
    expect(screen.getByText('Details unavailable')).toBeVisible();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
    expect(container.querySelector('[data-fragment-id="message-text"]')!.textContent).toBe('Original provider diagnostic: task complete is only text.');
    expect(container.querySelector('details')).not.toHaveAttribute('open');
    rerender(<MemoryRouter><UserMessage message={message} activeHighlight={{ owner: 'message-text', fragmentId: 'message-text', start: 0, end: 8 }} /></MemoryRouter>);
    expect(container.querySelector('details')).toHaveAttribute('open');
    expect(container.querySelector('mark')).toHaveTextContent('Original');
  });
});

describe('Global coordinator tool results', () => {
  it('renders queued delivery truthfully with recipient navigation', () => {
    render(
      <MemoryRouter>
        <SendConversationMessageView response={{
          outcome: 'queued_as_steering', target: '@conv:product-1', conversation_id: 'transcript-1', message_id: 'message-1',
        }} />
      </MemoryRouter>,
    );
    expect(screen.getByText('Queued as steering')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Open conversation' })).toHaveAttribute('href', '/c/product-1');
    expect(screen.getByRole('link', { name: 'Open receiving transcript' })).toHaveAttribute('href', '/c/transcript-1?source_transcript=transcript-1');
    expect(screen.getByText('@conv:product-1')).toBeInTheDocument();
    expect(screen.getByText(/recipient understanding or completion is not implied/i)).toBeInTheDocument();
  });

  it('renders rejected delivery without implying acceptance', () => {
    render(
      <MemoryRouter>
        <SendConversationMessageView response={{
          outcome: 'rejected', target: '@transcript:transcript-2', conversation_id: 'transcript-2', message_id: 'message-2',
          reason_code: 'invalid_state_for_message', message: 'Recipient cannot accept messages in this state',
        }} />
      </MemoryRouter>,
    );
    expect(screen.getByText('Rejected')).toBeInTheDocument();
    expect(screen.getByText('Recipient cannot accept messages in this state')).toBeInTheDocument();
    expect(screen.getByText('message-2')).toBeInTheDocument();
    expect(screen.getByText('invalid_state_for_message')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Open target transcript' })).toHaveAttribute('href', '/c/transcript-2?source_transcript=transcript-2');
    expect(screen.queryByText(/understanding or completion/i)).not.toBeInTheDocument();
  });

  it('renders unwatch outcomes without claiming the watch list is empty', () => {
    const { rerender } = render(
      <MemoryRouter><UnwatchResultView response={{ product_conversation_id: 'product-2', ended: true }} /></MemoryRouter>,
    );
    expect(screen.getByText('Watch ended')).toBeInTheDocument();
    expect(screen.queryByText('No active watches.')).not.toBeInTheDocument();

    rerender(<MemoryRouter><UnwatchResultView response={{ product_conversation_id: 'product-2', ended: false }} /></MemoryRouter>);
    expect(screen.getByText('Watch not found')).toBeInTheDocument();
  });

  it('links the authoritative Bash environment owner and keeps IDs secondary', () => {
    render(
      <MemoryRouter>
        <ToolUseBlock
          block={{ type: 'tool_use', id: 'bash-owner', name: 'bash', input: { cmd: 'pwd', wait_seconds: 1 } }}
          result={{
            event_presentation: null,
            message_id: 'result-owner', sequence_id: 2, conversation_id: 'coordinator', message_type: 'tool', created_at: new Date().toISOString(),
            content: { tool_use_id: 'bash-owner', result: JSON.stringify({ command: 'pwd', output: '/repo', status: 'completed' }) },
            display_data: { coordinator_environment: {
              owner_name: 'Readable owner', owner_product_conversation_id: 'product-owner',
              work_scope_id: 'scope-owner', cwd: '/repo', project_path: '/repo',
            } },
          }}
          onOpenFile={undefined}
        />
      </MemoryRouter>,
    );
    expect(screen.getByRole('link', { name: 'Readable owner' })).toHaveAttribute('href', '/c/product-owner');
    expect(screen.getByRole('link', { name: 'Readable owner' })).toHaveAttribute('title', 'Owning conversation: Readable owner');
    expect(screen.getByText('scope-owner')).not.toBeVisible();
  });

  it('renders active watches with stable and current transcript links', () => {
    render(
      <MemoryRouter>
        <WatchingResultView response={[{
          product_conversation_id: 'product-3', current_transcript_id: 'transcript-3', current_state: { type: 'Idle' },
        }]} />
      </MemoryRouter>,
    );
    expect(screen.getByRole('link', { name: 'Open conversation' })).toHaveAttribute('href', '/c/product-3');
    expect(screen.getByRole('link', { name: 'current transcript' })).toHaveAttribute('href', '/c/transcript-3?source_transcript=transcript-3');
    expect(screen.getByText('product-3')).toBeInTheDocument();
    expect(screen.getByText('Idle')).toBeInTheDocument();
  });
});

let mockDensity: 'full' | 'compact' = 'full';

vi.mock('mermaid', () => ({
  default: {
    initialize: vi.fn(),
    render: vi.fn((_id: string, code: string) => Promise.resolve({
      svg: `<svg role="img" aria-label="Rendered Mermaid"><text>${code}</text></svg>`,
      bindFunctions: vi.fn(),
    })),
  },
}));

vi.mock('../hooks/useDensity', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../hooks/useDensity')>();
  return {
    ...actual,
    useDensity: () => ({ density: mockDensity, setDensity: vi.fn() }),
  };
});

vi.mock('../utils/clipboard', () => ({
  copyToClipboard: vi.fn().mockResolvedValue(true),
}));

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>();
  return {
    ...actual,
    api: {
      ...actual.api,
      getConversation: vi.fn(),
      getConversationSlug: vi.fn(),
      listForkProposals: vi.fn(),
      approveForkProposal: vi.fn(),
      dismissForkProposal: vi.fn(),
      requestChangesForkProposal: vi.fn(),
    },
  };
});

beforeEach(() => {
  mockDensity = 'full';
});
afterEach(() => {
  mockDensity = 'full';
});

function agentMessage(messageId: string, blocks: unknown[], sequenceId = 1): Message {
  return {
    event_presentation: null,
    message_id: messageId,
    sequence_id: sequenceId,
    conversation_id: 'agent-1',
    message_type: 'agent',
    content: blocks as Message['content'],
    display_data: null,
    created_at: '2026-01-01T00:00:00Z',
  };
}

function toolMessage(toolUseId: string, content: string, sequenceId = 2, displayData?: Record<string, unknown>): Message {
  return {
    event_presentation: null,
    message_id: `tool-${toolUseId}`,
    sequence_id: sequenceId,
    conversation_id: 'agent-1',
    message_type: 'tool',
    content: { tool_use_id: toolUseId, content, is_error: false },
    display_data: displayData ?? null,
    created_at: '2026-01-01T00:00:01Z',
  };
}

function systemMessage(messageId: string, text: string, sequenceId = 2): Message {
  return {
    event_presentation: null,
    message_id: messageId,
    sequence_id: sequenceId,
    conversation_id: 'agent-1',
    message_type: 'system',
    content: { text },
    display_data: null,
    created_at: '2026-01-01T00:00:01Z',
  };
}

function userMessage(messageId: string, text: string, options: { sequenceId?: number; isMeta?: boolean; displayData?: Record<string, unknown> | null; origin?: InputOrigin } = {}): Message {
  return {
    event_presentation: null,
    message_id: messageId,
    sequence_id: options.sequenceId ?? 2,
    conversation_id: 'agent-1',
    message_type: 'user',
    content: { text, ...(options.isMeta ? { is_meta: true } : {}) },
    origin: options.origin ?? { kind: options.isMeta ? 'system_generated' : 'user_api' },
    display_data: options.displayData ?? null,
    created_at: '2026-01-01T00:00:01Z',
  };
}

const baseConversation = {
  id: 'agent-1',
  slug: 'agent-1-slug',
  model: 'claude-haiku-4-5',
  cwd: '/tmp',
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
  message_count: 2,
  state: { type: 'idle' as const },
  browser_session_active: false,
};

class FakeEventSource {
  static instances: FakeEventSource[] = [];
  readonly url: string;
  readyState = 1;
  private listeners = new Map<string, Array<(event: MessageEvent) => void>>();

  constructor(url: string) {
    this.url = url;
    FakeEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: (event: MessageEvent) => void) {
    const existing = this.listeners.get(type) ?? [];
    existing.push(listener);
    this.listeners.set(type, existing);
  }

  close() {
    this.readyState = 2;
  }

  emit(type: string, data: unknown) {
    const event = { data: JSON.stringify(data) } as MessageEvent;
    for (const listener of this.listeners.get(type) ?? []) {
      listener(event);
    }
  }
}

function emitInit(
  source: FakeEventSource,
  messages: Message[],
  pendingEvents: unknown[] = [],
  conversation: unknown = baseConversation,
  replay: { anchor: number; tip: number } = { anchor: 100, tip: 100 },
) {
  source.emit('init', { opening: null,
    type: 'init',
    sequence_id: 100,
    transcript_generation: 1,
    transcript_coverage: 'complete',
    conversation,
    messages,
    steering_messages: [],
    agent_working: false,
    last_sequence_id: replay.tip,
    stream_incarnation: 'test-stream',
    presentation_mode: 'idle',
    context_window_size: 0,
    project_name: null,
    pending_anchor_sequence_id: replay.anchor,
    pending_events: pendingEvents,
    pending_truncated: false,
  });
}

describe('user message provenance rendering', () => {
  it('renders meta messages as observations instead of authored user bubbles', () => {
    render(
      <MemoryRouter>
        <UserMessage
          message={userMessage('meta', 'Background task completed while you were away.', {
            isMeta: true,
          })}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('Background task completed while you were away.').closest('.message')).toHaveClass('meta');
    expect(screen.queryByText('You')).not.toBeInTheDocument();
  });

  it('does not attribute historical or unattributed input to the user', () => {
    for (const origin of [{ kind: 'unknown_historical' } as const, undefined]) {
      const message = userMessage('old-input', 'Old text', { origin: { kind: 'unknown_historical' } });
      if (!origin) delete message.origin;
      const { unmount } = render(<MemoryRouter><UserMessage message={message} /></MemoryRouter>);
      expect(screen.getByText('Unknown input').closest('.message')).toHaveClass('meta');
      expect(screen.queryByText('You')).not.toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Copy input message' })).toBeInTheDocument();
      unmount();
    }
  });

  it('opens the pinned source message and tool, not the receiving message', () => {
    render(<MemoryRouter><UserMessage message={userMessage('recipient-message', 'forwarded', {
      origin: { kind: 'internal_conversation', product_conversation_id: 'source-product', transcript_id: 'source-member', source_call: { message_id: 'source-message', tool_use_id: 'source-tool' } },
    })} /></MemoryRouter>);
    expect(screen.getByRole('link', { name: 'transcript ID source-member · source call' })).toHaveAttribute('href', '/c/source-member?source_transcript=source-member&source_tool=source-tool#message-source-message');
  });

  it('shows both source identities without treating an aggregate route as a pinned transcript', () => {
    render(<MemoryRouter><UserMessage message={userMessage('received', 'From another conversation', {
      origin: { kind: 'internal_conversation', source_call: null, product_conversation_id: 'source-product', transcript_id: 'source-row' },
    })} /></MemoryRouter>);
    expect(screen.getByRole('link', { name: 'transcript ID source-row · source call unavailable' })).toHaveAttribute('href', '/c/source-row?source_transcript=source-row');
    expect(screen.getByText(/From conversation ID source-product/).closest('.message')).toHaveClass('meta');
    expect(screen.queryByRole('link', { name: /source-product/ })).not.toBeInTheDocument();
    expect(screen.queryByText('You')).not.toBeInTheDocument();
  });

  it('presents remote inputs as peer activity without local source links', () => {
    render(<MemoryRouter><>
      <UserMessage message={userMessage('remote-api', 'API input', {
        origin: { kind: 'remote_api', instance_id: 'peer-1' },
      })} />
      <UserMessage message={userMessage('remote-conversation', 'Conversation input', {
        origin: {
          kind: 'remote_conversation', instance_id: 'peer-1', product_conversation_id: 'source-product',
          transcript_id: 'source-row', source_call: { message_id: 'source-message', tool_use_id: 'source-call' },
        },
      })} />
      <UserMessage message={userMessage('remote-coordinator', 'Coordinator input', {
        origin: {
          kind: 'remote_coordinator', instance_id: 'peer-2', product_conversation_id: 'coordinator-product',
          transcript_id: 'coordinator-row', source_call: null,
        },
      })} />
    </></MemoryRouter>);

    expect(screen.getByText('Remote API').closest('.message')).toHaveClass('meta');
    expect(screen.getByText('From remote conversation').closest('.message')).toHaveClass('meta');
    expect(screen.getByText('From remote Coordinator').closest('.message')).toHaveClass('meta');
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
    expect(screen.queryByText('You')).not.toBeInTheDocument();
  });

  it('renders system-generated input as meta without claiming human authorship', () => {
    const { container } = render(<MemoryRouter><UserMessage message={userMessage('automatic', 'System prompt', {
      origin: { kind: 'system_generated' },
    })} /></MemoryRouter>);
    expect(container.querySelector('.message.meta')).toBeInTheDocument();
    expect(screen.getByText('System input')).toBeInTheDocument();
    expect(screen.queryByText('You')).not.toBeInTheDocument();
  });

  it('attributes authoritative queued steering separately from optimistic local input', () => {
    render(<MemoryRouter><>
      <QueuedUserMessage message={{ localId: 'queued', text: 'queued', images: [], status: 'steering_queued', origin: {
        kind: 'internal_conversation', source_call: null, product_conversation_id: 'source', transcript_id: 'source-row',
      } }} onRetry={() => {}} />
      <QueuedUserMessage message={{ localId: 'local', text: 'local', images: [], status: 'pending' }} onRetry={() => {}} />
    </></MemoryRouter>);
    expect(screen.getByRole('link', { name: 'transcript ID source-row · source call unavailable' })).toHaveAttribute('href', '/c/source-row?source_transcript=source-row');
    expect(screen.getByRole('link', { name: 'transcript ID source-row · source call unavailable' }).closest('.message')).toHaveClass('meta', 'steering-queued');
    expect(screen.getByText('User · API').closest('.message')).toHaveClass('user');
    expect(screen.queryByText('You')).not.toBeInTheDocument();
  });

  it('shows the origin of generated meta input instead of suppressing its sender', () => {
    render(
      <MemoryRouter>
        <UserMessage
          message={userMessage('generated-meta', 'Generated seed', {
            isMeta: true,
            origin: { kind: 'system_generated' },
          })}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('System input')).toBeInTheDocument();
    expect(screen.getByText('Generated seed')).toBeInTheDocument();
  });

  it('collapses system input to one line by default and expands it in place', () => {
    const text = 'Sub-agent results (2 completed):\n\nTask: "investigate"\nResult: full sub-agent answer body';
    const { container } = render(<MemoryRouter><UserMessage message={userMessage('sys-collapse', text, {
      isMeta: true, sequenceId: 17, origin: { kind: 'system_generated' },
    })} /></MemoryRouter>);
    const outer = container.querySelector('#message-sys-collapse');
    expect(outer).toHaveAttribute('data-sequence-id', '17');
    expect(outer).toHaveClass('meta', 'system-input-message', 'collapsed');
    const toggle = screen.getByRole('button', { name: /System input/ });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(toggle).toHaveTextContent('Sub-agent results (2 completed): Task: "investigate"');
    expect(container.querySelector('[data-fragment-id="message-text"]')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Copy system observation' })).not.toBeInTheDocument();

    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(container.querySelector('#message-sys-collapse')).toBe(outer);
    expect(outer).toHaveClass('expanded');
    expect(container.querySelector('[data-fragment-id="message-text"]')).toHaveTextContent('full sub-agent answer body');
    expect(screen.getByRole('button', { name: 'Copy system observation' })).toBeInTheDocument();

    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(container.querySelector('[data-fragment-id="message-text"]')).toBeNull();
  });

  it('expands a collapsed system input when find highlights its text', () => {
    const message = userMessage('sys-find', 'needle in system input', { isMeta: true, origin: { kind: 'system_generated' } });
    const { container, rerender } = render(<MemoryRouter><UserMessage message={message} /></MemoryRouter>);
    expect(container.querySelector('mark')).toBeNull();
    rerender(<MemoryRouter><UserMessage message={message} activeHighlight={{ owner: 'message-text', fragmentId: 'message-text', start: 0, end: 6 }} /></MemoryRouter>);
    expect(screen.getByRole('button', { name: /System input/ })).toHaveAttribute('aria-expanded', 'true');
    expect(container.querySelector('mark')).toHaveTextContent('needle');
  });

  it('expands a collapsed system input when find hits one of its attachments', () => {
    const message = { ...userMessage('sys-attach', 'with attachment', { isMeta: true, origin: { kind: 'system_generated' } }),
      content: { text: 'with attachment', is_meta: true, files: [{ original_name: 'report-needle.txt', size_bytes: 10, media_type: 'text/plain', stored_path: '/tmp/report-needle.txt' }] } } as Message;
    const { container } = render(<MemoryRouter><UserMessage message={message}
      activeHighlight={{ owner: 'message-attachment', fragmentId: 'message-attachment-0', start: 7, end: 13 }} /></MemoryRouter>);
    expect(screen.getByRole('button', { name: /System input/ })).toHaveAttribute('aria-expanded', 'true');
    expect(container.querySelector('[data-fragment-id="message-attachment-0"] mark')).toHaveTextContent('needle');
  });

  it('re-expands on a new find match after a manual collapse', () => {
    const message = userMessage('sys-refind', 'needle and needle', { isMeta: true, origin: { kind: 'system_generated' } });
    const { rerender } = render(<MemoryRouter><UserMessage message={message}
      activeHighlight={{ owner: 'message-text', fragmentId: 'message-text', start: 0, end: 6 }} /></MemoryRouter>);
    const toggle = screen.getByRole('button', { name: /System input/ });
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    rerender(<MemoryRouter><UserMessage message={message}
      activeHighlight={{ owner: 'message-text', fragmentId: 'message-text', start: 11, end: 17 }} /></MemoryRouter>);
    expect(screen.getByRole('button', { name: /System input/ })).toHaveAttribute('aria-expanded', 'true');
  });

  it('keeps a system input expanded across unmount and remount of its row', () => {
    const message = userMessage('sys-remount', 'remount body', { isMeta: true, origin: { kind: 'system_generated' } });
    const first = render(<MemoryRouter><UserMessage message={message} /></MemoryRouter>);
    fireEvent.click(screen.getByRole('button', { name: /System input/ }));
    first.unmount();
    const { container } = render(<MemoryRouter><UserMessage message={message} /></MemoryRouter>);
    expect(screen.getByRole('button', { name: /System input/ })).toHaveAttribute('aria-expanded', 'true');
    expect(container.querySelector('[data-fragment-id="message-text"]')).toHaveTextContent('remount body');
  });

  it('renders a sub-agent opening task as a normal prompt, not a collapsed system input', () => {
    const { container } = render(<MemoryRouter><UserMessage message={userMessage('sub-open', 'Audit the migration', {
      sequenceId: 1, origin: { kind: 'sub_agent_task' },
    })} /></MemoryRouter>);
    const outer = container.querySelector('#message-sub-open');
    expect(outer).toHaveClass('message', 'user');
    expect(outer).not.toHaveClass('system-input-message');
    expect(screen.getByText('Sub-agent task')).toBeInTheDocument();
    expect(screen.getByText('Audit the migration')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /System input/ })).not.toBeInTheDocument();
  });

  it('labels user-facing API input by channel', () => {
    render(
      <MemoryRouter>
        <UserMessage message={userMessage('plain-user', 'Hello there')} />
      </MemoryRouter>,
    );

    expect(screen.getByText('User · API').closest('.message')).toHaveClass('user');
    expect(screen.queryByText('Background task observation')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Copy input message' })).toBeInTheDocument();
  });
});

describe('historical retired tool rendering', () => {
  it('renders commission_review input and error result through the generic read-only tool renderer', () => {
    const result = toolMessage('historical-review-tool', JSON.stringify({ content: 'commission_review is unavailable because the capability was retired', is_error: true }));
    render(<MemoryRouter><AgentMessage message={agentMessage('historical-review-agent', [{ type: 'tool_use', id: 'historical-review-tool', name: 'commission_review', input: { brief: 'Review before merge' } }])} toolResults={new Map([['historical-review-tool', result]])} onOpenFile={undefined} /></MemoryRouter>);
    expect(screen.getByText('commission_review')).toBeInTheDocument();
    expect(screen.getByText(/Review before merge/)).toBeInTheDocument();
    expect(screen.getByText(/capability was retired/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Open full review/i })).not.toBeInTheDocument();
  });
});

describe('inline tool timers', () => {
  it.each(['full', 'compact'] as const)('shows simultaneous calls and a settled sibling before the full checkpoint (%s)', (density) => {
    mockDensity = density;
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-01-01T00:00:10Z'));
    const calls = ['one', 'two', 'three', 'four', 'five'].map((id) => ({
      id, name: 'read_file', input: { path: `${id}.md` },
    }));
    const agent = agentMessage('concurrent-round', calls.map((call) => ({ type: 'tool_use', ...call })));
    agent.display_data = { tool_starts: { one: 1000, two: 1000, three: 1000, four: 1000 } };
    const activity = getToolActivity({
      type: 'tool_executing', current_tool: calls[0]!, remaining_tools: [calls[1]!, calls[2]!, calls[4]!],
      assistant_message: { message_id: agent.message_id },
      completed_results: [{ tool_use_id: 'four', outcome: { type: 'error', output: 'Read failed' }, duration_ms: 400 }],
    });
    render(<MemoryRouter><AgentMessage message={agent} toolResults={new Map()} toolActivity={activity} /></MemoryRouter>);
    if (density === 'full') {
      expect(document.querySelectorAll('.tool-block-elapsed')).toHaveLength(3);
      expect(document.querySelector('[data-tool-id="four"]')).toHaveTextContent('Read failed');
      expect(document.querySelector('[data-tool-id="four"] .tool-block-elapsed')).toBeNull();
      expect(document.querySelector('[data-tool-id="five"]')).toHaveTextContent('Pending');
      expect(document.querySelector('[data-tool-id="five"] .tool-block-elapsed')).toBeNull();
    } else {
      const cards = Array.from(document.querySelectorAll('.compact-tool-card'));
      expect(cards.map((card) => card.getAttribute('data-tool-id'))).toEqual(['one', 'two', 'three', 'four', 'five']);
      expect(document.querySelector('[data-tool-id="four"]')).toHaveTextContent('failed');
      expect(document.querySelector('[data-tool-id="five"]')).toHaveTextContent('queued');
      expect(screen.getAllByText(/^running · /)).toHaveLength(3);
    }
    expect(screen.queryByText('result not received')).not.toBeInTheDocument();
  });

  it('renders a visible waiting state when a tool_use has no matching result', () => {
    const debugSpy = vi.spyOn(console, 'debug').mockImplementation(() => {});

    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-missing-tool-result', [{
            type: 'tool_use',
            id: 'tool-missing',
            name: 'read_file',
            input: { path: 'README.md' },
          }])}
          toolResults={new Map()}
          onOpenFile={undefined}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('Waiting for tool result')).toBeInTheDocument();
    expect(screen.getByText('result not received')).toBeInTheDocument();
    expect(debugSpy).toHaveBeenCalledWith(
      '[MessageComponents] rendering missing tool result',
      expect.objectContaining({
        tool_use_id: 'tool-missing',
        tool_call_id: 'tool-missing',
        known_result_ids: [],
      }),
    );

    debugSpy.mockRestore();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('stops the live elapsed counter when a live-arriving tool result renders after an interleaved system message', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-01-01T00:00:10Z'));

    const startedAtMs = Date.parse('2026-01-01T00:00:00Z');
    const agent = agentMessage('agent-tool-timer', [{
      type: 'tool_use',
      id: 'tool-read',
      name: 'read_file',
      input: { path: 'README.md' },
    }]);
    agent.display_data = { tool_starts: { 'tool-read': startedAtMs } };

    const initialUnits = buildRenderUnits({
      messages: [agent],
      pendingMessages: [],
      convState: { type: 'idle' },
      streamingHandle: null,
    });
    const initialUnit = initialUnits.historicalUnits.find((u) => u.kind === 'tool_only_agent_turn_group');
    const initialTurn = initialUnit?.kind === 'tool_only_agent_turn_group' ? initialUnit.members[0] : undefined;
    if (!initialTurn) throw new Error('missing initial agent turn');

    const { rerender } = render(
      <MemoryRouter>
        <AgentMessage
          message={initialTurn.agent}
          toolResults={initialTurn.toolResultsByUseId}
          onOpenFile={undefined}
          toolActivity={getToolActivity({ type: 'tool_executing', current_tool: { id: 'tool-read', name: 'read_file', input: {} }, remaining_tools: [], assistant_message: { message_id: 'agent-tool-timer' } })}
        />
      </MemoryRouter>,
    );

    expect(document.querySelector('.tool-block-elapsed')).toHaveTextContent('• 10s');

    const completedResult = toolMessage('tool-read', '# README\nDone', 3);
    completedResult.display_data = { duration_ms: 1234 };
    const liveUnits = buildRenderUnits({
      messages: [
        agent,
        systemMessage('sys-live', 'tool completed', 2),
        completedResult,
      ],
      pendingMessages: [],
      convState: { type: 'idle' },
      streamingHandle: null,
    });
    const liveUnit = liveUnits.historicalUnits.find((u) => u.kind === 'tool_only_agent_turn_group');
    const liveTurn = liveUnit?.kind === 'tool_only_agent_turn_group' ? liveUnit.members[0] : undefined;
    if (!liveTurn) throw new Error('missing live agent turn');

    rerender(
      <MemoryRouter>
        <AgentMessage
          message={liveTurn.agent}
          toolResults={liveTurn.toolResultsByUseId}
          onOpenFile={undefined}
          toolActivity={getToolActivity({ type: 'tool_executing', current_tool: { id: 'tool-read', name: 'read_file', input: {} }, remaining_tools: [], assistant_message: { message_id: 'agent-tool-timer' } })}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('read_file')).toBeInTheDocument();
    const completedRead = document.querySelector('[data-tool-id="tool-read"]');
    expect(completedRead).toHaveTextContent('# README');
    expect(completedRead).toHaveTextContent('Done');
    expect(document.querySelector('.tool-block-elapsed')).toBeNull();
    expect(screen.getByText('• 1.2s')).toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });

    expect(document.querySelector('.tool-block-elapsed')).toBeNull();
    expect(screen.getByText('• 1.2s')).toBeInTheDocument();
    expect(screen.queryByText('• 40s')).not.toBeInTheDocument();
  });


  it('only shows live elapsed on the current tool when a later tool has started', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-01-01T00:00:24Z'));

    const agent = agentMessage('agent-current-tool-only', [
      {
        type: 'tool_use',
        id: 'tool-bash',
        name: 'bash',
        input: { op: 'run', cmd: 'ls -la', wait_seconds: 10 },
      },
      {
        type: 'tool_use',
        id: 'tool-read',
        name: 'read_file',
        input: { path: 'SPEARS.md' },
      },
    ]);
    agent.display_data = {
      tool_starts: {
        'tool-bash': Date.parse('2026-01-01T00:00:00Z'),
        'tool-read': Date.parse('2026-01-01T00:00:13Z'),
      },
    };

    render(
      <MemoryRouter>
        <AgentMessage
          message={agent}
          toolResults={new Map()}
          onOpenFile={undefined}
          toolActivity={getToolActivity({ type: 'tool_executing', current_tool: { id: 'tool-read', name: 'read_file', input: {} }, remaining_tools: [], assistant_message: { message_id: agent.message_id } })}
        />
      </MemoryRouter>,
    );

    const bashCard = document.querySelector('[data-tool-id="tool-bash"]');
    const readCard = document.querySelector('[data-tool-id="tool-read"]');
    expect(bashCard).not.toBeNull();
    expect(readCard).not.toBeNull();
    expect(bashCard?.querySelector('.tool-block-elapsed')).toBeNull();
    expect(readCard?.querySelector('.tool-block-elapsed')).toHaveTextContent('• 11s');
    expect(screen.queryByText('• 24s')).not.toBeInTheDocument();
  });

  it('does not show missing-result warnings for queued tools in the latest active turn', () => {
    const agent = agentMessage('agent-queued-tools', [
      { type: 'tool_use', id: 'tool-read-a', name: 'read_file', input: { path: 'a.md' } },
      { type: 'tool_use', id: 'tool-read-b', name: 'read_file', input: { path: 'b.md' } },
    ]);

    render(
      <MemoryRouter>
        <AgentMessage
          message={agent}
          toolResults={new Map()}
          onOpenFile={undefined}
          toolActivity={getToolActivity({ type: 'tool_executing', current_tool: { id: 'tool-read-a', name: 'read_file', input: {} }, remaining_tools: [{ id: 'tool-read-b', name: 'read_file', input: {} }], assistant_message: { message_id: agent.message_id } })}
          isLatestAgentMessage={true}
        />
      </MemoryRouter>,
    );

    expect(screen.queryByText('result not received')).not.toBeInTheDocument();
  });
  it('renders consecutive tool-only agent messages in one compact grid and expands exact detail', () => {
    mockDensity = 'compact';
    const first = agentMessage('agent-grid-a', [
      { type: 'tool_use', id: 'grid-read', name: 'read_file', input: { path: 'a.md' } },
      { type: 'tool_use', id: 'grid-search', name: 'search', input: { pattern: 'needle' } },
    ], 2);
    const second = agentMessage('agent-grid-b', [
      { type: 'tool_use', id: 'grid-keyword', name: 'keyword_search', input: { query: 'tool grid' } },
      { type: 'tool_use', id: 'grid-bash', name: 'bash', input: { cmd: 'pnpm test' } },
    ], 3);
    const members = [
      { kind: 'agent_turn' as const, key: first.message_id, agent: first, toolResultsByUseId: new Map(), isFirstInTurn: true },
      { kind: 'agent_turn' as const, key: second.message_id, agent: second, toolResultsByUseId: new Map(), isFirstInTurn: false },
    ];
    Element.prototype.scrollIntoView = vi.fn();

    render(<MemoryRouter><ToolOnlyAgentTurnGroup members={members} /></MemoryRouter>);

    const strip = screen.getByRole('list', { name: 'Tool calls' });
    expect(strip.querySelectorAll('.compact-tool-card')).toHaveLength(4);
    expect(strip.querySelector('.compact-tool-card.wide')).toHaveTextContent('bash');
    expect(screen.getByRole('button', { name: /keyword_search:.*expand tool detail/i }).closest('.compact-tool-card')).toHaveAttribute('data-sequence-id', '3');
    expect(strip.querySelectorAll('.compact-tool-owner-copy .message-mobile-copy')).toHaveLength(2);

    fireEvent.click(screen.getByRole('button', { name: /read_file:.*expand tool detail/i }));

    const remainingStrip = screen.getByRole('list', { name: 'Tool calls' });
    expect(remainingStrip.querySelectorAll('.compact-tool-card')).toHaveLength(3);
    expect(screen.queryByRole('button', { name: /read_file:.*expand tool detail/i })).not.toBeInTheDocument();
    expect(within(remainingStrip).getAllByRole('button', { name: /search:.*expand tool detail/i }).length).toBeGreaterThan(0);
    expect(document.querySelector('.compact-tool-selected-detail [data-tool-id="grid-read"]')).not.toBeNull();
    expect(document.querySelector('.compact-tool-selected-detail [data-tool-id="grid-search"]')).toBeNull();
    expect(Element.prototype.scrollIntoView).toHaveBeenCalled();
  });

  it('does not store an expansion target for a missing tool id', () => {
    mockDensity = 'compact';
    const owner = agentMessage('agent-missing-tool-id', [
      { type: 'tool_use', name: 'read_file', input: { path: 'missing-id.md' } } satisfies ContentBlock,
      { type: 'tool_use', id: 'present-tool-id', name: 'search', input: { pattern: 'present' } },
    ], 2);

    render(<MemoryRouter><ToolOnlyAgentTurnGroup members={[
      { kind: 'agent_turn', key: owner.message_id, agent: owner, toolResultsByUseId: new Map(), isFirstInTurn: true },
    ]} /></MemoryRouter>);

    const missingIdButton = screen.getByRole('button', { name: /read_file:.*missing-id\.md.*expand tool detail/i });
    expect(missingIdButton).toBeDisabled();
    fireEvent.click(missingIdButton);

    expect(document.querySelector('.compact-tool-selected-detail')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: /search:.*expand tool detail/i }));

    expect(document.querySelector('.compact-tool-selected-detail [data-tool-id="present-tool-id"]')).not.toBeNull();
    expect(document.querySelectorAll('.compact-tool-selected-detail [data-tool-id]')).toHaveLength(1);
  });

  it('renders one copy action for an owning message when expanding a middle compact tool', () => {
    mockDensity = 'compact';
    const owner = agentMessage('agent-copy-split', [
      { type: 'tool_use', id: 'copy-read', name: 'read_file', input: { path: 'a.md' } },
      { type: 'tool_use', id: 'copy-search', name: 'search', input: { pattern: 'needle' } },
      { type: 'tool_use', id: 'copy-bash', name: 'bash', input: { op: 'run', cmd: 'echo done' } },
    ], 2);

    render(<MemoryRouter><ToolOnlyAgentTurnGroup members={[
      { kind: 'agent_turn', key: owner.message_id, agent: owner, toolResultsByUseId: new Map(), isFirstInTurn: true },
    ]} /></MemoryRouter>);

    expect(document.querySelectorAll('.compact-tool-owner-copy .message-mobile-copy')).toHaveLength(1);

    fireEvent.click(screen.getByRole('button', { name: /search:.*expand tool detail/i }));

    expect(document.querySelectorAll('.compact-tool-owner-copy .message-mobile-copy')).toHaveLength(1);
    expect(document.querySelectorAll('.compact-tool-selected-detail .message-mobile-copy')).toHaveLength(0);
  });

  it('keeps one owner copy action when expanding a singleton compact owner', () => {
    mockDensity = 'compact';
    const owner = agentMessage('agent-copy-singleton', [
      { type: 'tool_use', id: 'copy-singleton-read', name: 'read_file', input: { path: 'only.md' } },
    ], 2);

    render(<MemoryRouter><ToolOnlyAgentTurnGroup members={[
      { kind: 'agent_turn', key: owner.message_id, agent: owner, toolResultsByUseId: new Map(), isFirstInTurn: true },
    ]} /></MemoryRouter>);

    expect(document.querySelectorAll('.compact-tool-owner-copy .message-mobile-copy')).toHaveLength(1);

    fireEvent.click(screen.getByRole('button', { name: /read_file:.*expand tool detail/i }));

    expect(document.querySelectorAll('.compact-tool-owner-copy .message-mobile-copy')).toHaveLength(1);
    expect(document.querySelectorAll('.compact-tool-selected-detail .message-mobile-copy')).toHaveLength(1);
    expect(document.querySelectorAll('.compact-tool-selected-detail .assistant-message-toolbar')).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Copy command' })).toBeInTheDocument();
  });

  it('keeps continuation chrome controls on ordinary messages, not inside expanded compact detail', () => {
    mockDensity = 'compact';
    const owner = agentMessage('agent-copy-continuation', [
      { type: 'tool_use', id: 'copy-continuation-read', name: 'read_file', input: { path: 'continuation.md' } },
    ], 2);
    const { container } = render(<MemoryRouter><>
      <AgentMessage message={agentMessage('agent-normal-continuation', [{ type: 'text', text: 'Normal continuation.' }])} toolResults={new Map()} isFirstInTurn={false} />
      <ToolOnlyAgentTurnGroup members={[
        { kind: 'agent_turn', key: owner.message_id, agent: owner, toolResultsByUseId: new Map(), isFirstInTurn: false },
      ]} />
    </></MemoryRouter>);

    expect(container.querySelector('.assistant-message-toolbar--continuation')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Copy Phoenix message' })).toHaveLength(2);
    fireEvent.click(screen.getByRole('button', { name: /read_file:.*expand tool detail/i }));
    expect(document.querySelectorAll('.compact-tool-selected-detail .assistant-message-toolbar')).toHaveLength(0);
    expect(document.querySelector('.compact-tool-selected-detail .message-mobile-copy')).toBeInTheDocument();
  });

  it('keeps an expanded older compact tool before newer appended tools in DOM chronology', () => {
    mockDensity = 'compact';
    const first = agentMessage('agent-chronology-a', [
      { type: 'tool_use', id: 'chronology-a', name: 'read_file', input: { path: 'a.md' } },
    ], 2);
    const second = agentMessage('agent-chronology-b', [
      { type: 'tool_use', id: 'chronology-b', name: 'search', input: { pattern: 'B' } },
    ], 3);
    const third = agentMessage('agent-chronology-c', [
      { type: 'tool_use', id: 'chronology-c', name: 'bash', input: { op: 'run', cmd: 'echo C' } },
    ], 4);
    Element.prototype.scrollIntoView = vi.fn();

    const initialMembers = [
      { kind: 'agent_turn' as const, key: first.message_id, agent: first, toolResultsByUseId: new Map(), isFirstInTurn: true },
    ];
    const appendedMembers = [
      ...initialMembers,
      { kind: 'agent_turn' as const, key: second.message_id, agent: second, toolResultsByUseId: new Map(), isFirstInTurn: false },
      { kind: 'agent_turn' as const, key: third.message_id, agent: third, toolResultsByUseId: new Map(), isFirstInTurn: false },
    ];
    const { rerender } = render(<MemoryRouter><ToolOnlyAgentTurnGroup members={initialMembers} /></MemoryRouter>);

    fireEvent.click(screen.getByRole('button', { name: /read_file:.*expand tool detail/i }));
    expect(document.querySelector('.compact-tool-selected-detail [data-tool-id="chronology-a"]')).not.toBeNull();

    rerender(<MemoryRouter><ToolOnlyAgentTurnGroup members={appendedMembers} /></MemoryRouter>);

    const group = document.querySelector('.compact-tool-group');
    const chronology = Array.from(document.querySelectorAll<HTMLElement>('[data-tool-id]'))
      .map((node) => node.dataset['toolId']);
    expect(chronology).toEqual(['chronology-a', 'chronology-b', 'chronology-c']);

    fireEvent.click(screen.getByRole('button', { name: /collapse expanded tool detail/i }));

    expect(document.querySelector('.compact-tool-selected-detail')).toBeNull();
    expect(document.querySelector('.compact-tool-group')).toBe(group);
    expect(document.activeElement).toBe(screen.getByRole('button', { name: /read_file:.*expand tool detail/i }));
  });

  it('retains prose annotation anchors while excluding expanded tool arguments after empty chrome removal', () => {
    const tool = agentMessage('agent-selection-tool', [
      { type: 'tool_use', id: 'selection-read', name: 'read_file', input: { path: 'selection.md' } },
    ], 2);
    const prose = agentMessage('agent-selection-prose', [{ type: 'text', text: 'Readable prose stays commentable.' }], 3);
    render(<MemoryRouter><div id="messages">
      <AgentMessage message={tool} toolResults={new Map()} onOpenFile={undefined}
        forceExpandedTools visibleToolUseId="selection-read" suppressMessageCopy isFirstInTurn={false} />
      <AgentMessage message={prose} toolResults={new Map()} onOpenFile={undefined} isFirstInTurn={false} />
    </div></MemoryRouter>);
    const selection = window.getSelection()!;
    const selectContents = (element: Element) => {
      const range = document.createRange();
      range.selectNodeContents(element);
      selection.removeAllRanges();
      selection.addRange(range);
    };
    const toolInput = document.querySelector('.tool-block-input')!;
    expect(toolInput.closest('[data-inline-reaction-message]')).toHaveAttribute('data-inline-reaction-message', tool.message_id);
    expect(toolInput.closest('.message')?.querySelector('.assistant-message-toolbar')).toBeNull();
    selectContents(toolInput);
    expect(readReactionSelection(selection, [tool, prose])).toBeNull();
    selectContents(document.querySelector('.agent-text-block p')!);
    const eligible = readReactionSelection(selection, [tool, prose]);
    expect(eligible?.source.messageId).toBe(prose.message_id);
    expect(eligible?.source.quote).toBe('Readable prose stays commentable.');
    expect(eligible?.source.textAnchor?.start.fragmentId).toBeTruthy();
    selection.removeAllRanges();
  });

  it('restores collapse focus inside the owning group when tool use ids recur', () => {
    mockDensity = 'compact';
    const earlier = agentMessage('agent-duplicate-earlier', [
      { type: 'tool_use', id: 'duplicate-tool', name: 'read_file', input: { path: 'earlier.md' } },
    ], 2);
    const later = agentMessage('agent-duplicate-later', [
      { type: 'tool_use', id: 'duplicate-tool', name: 'read_file', input: { path: 'later.md' } },
      { type: 'tool_use', id: 'later-tail', name: 'search', input: { pattern: 'tail' } },
    ], 4);
    Element.prototype.scrollIntoView = vi.fn();

    render(<MemoryRouter>
      <>
        <ToolOnlyAgentTurnGroup members={[
          { kind: 'agent_turn', key: earlier.message_id, agent: earlier, toolResultsByUseId: new Map(), isFirstInTurn: true },
        ]} />
        <ToolOnlyAgentTurnGroup members={[
          { kind: 'agent_turn', key: later.message_id, agent: later, toolResultsByUseId: new Map(), isFirstInTurn: false },
        ]} />
      </>
    </MemoryRouter>);

    const laterButton = Array.from(screen.getAllByRole('button', { name: /read_file:.*expand tool detail/i }))
      .find((button) => button.closest('[data-message-id="agent-duplicate-later"]'));
    expect(laterButton).toBeDefined();
    fireEvent.click(laterButton!);

    fireEvent.click(screen.getByRole('button', { name: /collapse expanded tool detail/i }));

    expect(document.activeElement).toHaveAccessibleName(/read_file:.*later\.md.*expand tool detail/i);
    expect(document.activeElement?.closest('[data-message-id="agent-duplicate-later"]')).not.toBeNull();
    expect(document.activeElement?.closest('[data-message-id="agent-duplicate-earlier"]')).toBeNull();
  });

  it('remounts expanded detail state when recurring tool use ids switch owners', () => {
    mockDensity = 'compact';
    const earlier = agentMessage('agent-recurring-key-earlier', [
      { type: 'tool_use', id: 'recurring-key-tool', name: 'read_file', input: { path: 'earlier.md' } },
    ], 2);
    const later = agentMessage('agent-recurring-key-later', [
      { type: 'tool_use', id: 'recurring-key-tool', name: 'read_file', input: { path: 'later.md' } },
    ], 4);

    render(<MemoryRouter><ToolOnlyAgentTurnGroup members={[
      { kind: 'agent_turn', key: earlier.message_id, agent: earlier, toolResultsByUseId: new Map(), isFirstInTurn: true },
      { kind: 'agent_turn', key: later.message_id, agent: later, toolResultsByUseId: new Map(), isFirstInTurn: false },
    ]} /></MemoryRouter>);

    const buttons = screen.getAllByRole('button', { name: /read_file:.*expand tool detail/i });
    const earlierButton = buttons.find((button) => button.closest('[data-message-id="agent-recurring-key-earlier"]'));
    expect(earlierButton).toBeDefined();

    fireEvent.click(earlierButton!);
    const earlierDetail = document.querySelector('.compact-tool-selected-detail');
    const earlierAgentMessage = earlierDetail?.querySelector('#message-agent-recurring-key-earlier');
    expect(earlierAgentMessage).not.toBeNull();

    const laterButton = screen.getAllByRole('button', { name: /read_file:.*expand tool detail/i })
      .find((button) => button.closest('[data-message-id="agent-recurring-key-later"]'));
    expect(laterButton).toBeDefined();
    fireEvent.click(laterButton!);
    const laterDetail = document.querySelector('.compact-tool-selected-detail');
    const laterAgentMessage = laterDetail?.querySelector('#message-agent-recurring-key-later');
    expect(laterAgentMessage).not.toBeNull();
    expect(laterAgentMessage).not.toBe(earlierAgentMessage);
    expect(laterDetail?.querySelector('#message-agent-recurring-key-earlier')).toBeNull();
  });

  it('renders response-level retry metadata once when one message owns multiple tools', () => {
    mockDensity = 'compact';
    const owner = { ...agentMessage('agent-retry-multi', [
      { type: 'tool_use', id: 'retry-multi-read', name: 'read_file', input: { path: 'a.md' } },
      { type: 'tool_use', id: 'retry-multi-search', name: 'search', input: { pattern: 'needle' } },
    ], 2), display_data: { retry_count: 1 } };

    render(<MemoryRouter><ToolOnlyAgentTurnGroup members={[
      { kind: 'agent_turn', key: owner.message_id, agent: owner, toolResultsByUseId: new Map(), isFirstInTurn: true },
    ]} /></MemoryRouter>);

    expect(screen.getAllByText('retried 1x')).toHaveLength(1);
    expect(screen.getByLabelText('Response retry audit')).toContainElement(screen.getByText('retried 1x'));
    expect(document.querySelectorAll('.compact-tool-owner-copy .message-mobile-copy')).toHaveLength(1);
  });

  it('routes a grouped compact card context menu to its owning message', async () => {
    mockDensity = 'compact';
    const first = agentMessage('agent-context-a', [
      { type: 'tool_use', id: 'context-read', name: 'read_file', input: { path: 'first.md' } },
    ], 2);
    const second = agentMessage('agent-context-b', [
      { type: 'tool_use', id: 'context-search', name: 'search', input: { pattern: 'second owner' } },
    ], 3);

    render(
      <MemoryRouter>
        <div id="messages">
          <ToolOnlyAgentTurnGroup members={[
            { kind: 'agent_turn', key: first.message_id, agent: first, toolResultsByUseId: new Map(), isFirstInTurn: true },
            { kind: 'agent_turn', key: second.message_id, agent: second, toolResultsByUseId: new Map(), isFirstInTurn: false },
          ]} />
          <MessageContextMenu messages={[first, second]} />
        </div>
      </MemoryRouter>,
    );

    fireEvent.contextMenu(screen.getByRole('button', { name: /search:.*expand tool detail/i }), { clientX: 20, clientY: 30 });
    fireEvent.click(await screen.findByRole('button', { name: 'Copy as Plain Text' }));

    expect(copyToClipboard).toHaveBeenCalledWith(expect.stringContaining('second owner'));
    expect(copyToClipboard).not.toHaveBeenCalledWith(expect.stringContaining('first.md'));
  });

  it('routes grouped context-menu viewer opens by stable message id even when sequence ids collide', async () => {
    mockDensity = 'compact';
    const first = agentMessage('agent-context-a', [
      { type: 'tool_use', id: 'context-read', name: 'read_file', input: { path: 'first.md' } },
    ], 2);
    const second = agentMessage('agent-context-b', [
      { type: 'tool_use', id: 'context-search', name: 'search', input: { pattern: 'second owner' } },
    ], 2);
    const events: Array<{ sequenceId: number; messageId?: string }> = [];
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ sequenceId: number; messageId?: string }>).detail;
      events.push(detail);
    };
    window.addEventListener(OPEN_MESSAGE_VIEWER_EVENT, handler);

    render(
      <MemoryRouter>
        <div id="messages">
          <ToolOnlyAgentTurnGroup members={[
            { kind: 'agent_turn', key: first.message_id, agent: first, toolResultsByUseId: new Map(), isFirstInTurn: true },
            { kind: 'agent_turn', key: second.message_id, agent: second, toolResultsByUseId: new Map(), isFirstInTurn: false },
          ]} />
          <MessageContextMenu messages={[first, second]} />
        </div>
      </MemoryRouter>,
    );

    fireEvent.contextMenu(screen.getByRole('button', { name: /search:.*expand tool detail/i }), { clientX: 20, clientY: 30 });
    fireEvent.click(await screen.findByRole('button', { name: 'Copy as Plain Text' }));

    expect(copyToClipboard).toHaveBeenCalledWith(expect.stringContaining('second owner'));
    expect(copyToClipboard).not.toHaveBeenCalledWith(expect.stringContaining('first.md'));
    expect(events).toEqual([]);
    window.removeEventListener(OPEN_MESSAGE_VIEWER_EVENT, handler);
  });

  it('preserves retry audit metadata in a collapsed tool group', () => {
    mockDensity = 'compact';
    const first = agentMessage('agent-retry-a', [
      { type: 'tool_use', id: 'retry-read', name: 'read_file', input: { path: 'a.md' } },
    ], 2);
    const second = { ...agentMessage('agent-retry-b', [
      { type: 'tool_use', id: 'retry-search', name: 'search', input: { pattern: 'needle' } },
    ], 3), display_data: { retry_count: 2 } };

    render(<MemoryRouter><ToolOnlyAgentTurnGroup members={[
      { kind: 'agent_turn', key: first.message_id, agent: first, toolResultsByUseId: new Map(), isFirstInTurn: true },
      { kind: 'agent_turn', key: second.message_id, agent: second, toolResultsByUseId: new Map(), isFirstInTurn: false },
    ]} /></MemoryRouter>);

    expect(screen.getByText('retried 2x')).toBeInTheDocument();
    expect(screen.getByText('retried 2x').closest('.compact-tool-group-audit')).not.toBeNull();
    expect(screen.getByText('retried 2x').closest('.compact-tool-card')).toBeNull();
  });

  it('preserves the vertical detailed rendering for a tool-only group in full density', () => {
    const first = agentMessage('agent-full-a', [
      { type: 'tool_use', id: 'full-read', name: 'read_file', input: { path: 'a.md' } },
    ], 2);
    const second = agentMessage('agent-full-b', [
      { type: 'tool_use', id: 'full-search', name: 'search', input: { pattern: 'needle' } },
    ], 3);

    render(
      <MemoryRouter>
        <ToolOnlyAgentTurnGroup members={[
          { kind: 'agent_turn', key: first.message_id, agent: first, toolResultsByUseId: new Map(), isFirstInTurn: true },
          { kind: 'agent_turn', key: second.message_id, agent: second, toolResultsByUseId: new Map(), isFirstInTurn: false },
        ]} />
      </MemoryRouter>,
    );

    expect(document.querySelectorAll('.message.agent')).toHaveLength(2);
    expect(document.querySelectorAll('.tool-only-agent-turn-group-member')).toHaveLength(2);
    expect(document.querySelectorAll('.tool-block')).toHaveLength(2);
    expect(document.querySelector('.compact-tool-strip')).toBeNull();
  });

  it('renders compact bash cards with identity, final status+duration, and output tail from existing results', () => {
    mockDensity = 'compact';
    const agent = agentMessage('agent-compact-bash', [
      {
        type: 'tool_use',
        id: 'tool-bash',
        name: 'bash',
        input: { op: 'wait', handle: 'b-22', wait_seconds: 5 },
      },
    ]);
    const result = toolMessage('tool-bash', JSON.stringify({
      status: 'exited',
      exit_code: 0,
      duration_ms: 1840,
      lines: [
        { offset: 1, bytes: ' ✓ src/components/MessageComponents.test.tsx (68 tests)' },
        { offset: 2, bytes: ' Test Files  1 passed' },
      ],
    }), 2);

    render(
      <MemoryRouter>
        <AgentMessage
          message={agent}
          toolResults={new Map([['tool-bash', result]])}
          onOpenFile={undefined}
          forceExpandedText={false}
        />
      </MemoryRouter>,
    );

    const compactCard = document.querySelector('.compact-tool-card');
    expect(compactCard).not.toBeNull();
    expect(screen.getByText('bash')).toBeInTheDocument();
    expect(screen.getByText('exit 0 · 1.8s')).toBeInTheDocument();
    expect(screen.getByText('wait b-22')).toBeInTheDocument();
    expect(screen.getByText('✓ src/components/MessageComponents.test.tsx (68 tests) · Test Files 1 passed')).toBeInTheDocument();
    expect(document.querySelector('.compact-tool-card-identity')).not.toBeNull();
    expect(document.querySelector('.compact-tool-card-summary-tail')).not.toBeNull();
  });

  it('renders typed bash output with bounded log viewport, partial affordance, truncation notice, and friendly durations', () => {
    const agent = agentMessage('agent-bash-typed-live', [
      {
        type: 'tool_use',
        id: 'tool-bash',
        name: 'bash',
        input: { op: 'wait', handle: 'b-22', wait_seconds: 5 },
      },
    ]);
    const result = toolMessage('tool-bash', JSON.stringify({
      status: 'still_running',
      handle: 'b-22',
      label: 'fixture-vitest',
      waited_ms: 1840,
      truncated_before: true,
      lines: [
        { offset: 41, bytes: ' ✓ src/components/MessageComponents.test.tsx (68 tests)' },
        { offset: 42, bytes: ' Test Files  1 passed' },
      ],
      partial: 'watching for file changes',
    }), 2);

    render(
      <MemoryRouter>
        <AgentMessage
          message={agent}
          toolResults={new Map([['tool-bash', result]])}
          onOpenFile={undefined}
          forceExpandedText={false}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('still running')).toBeInTheDocument();
    expect(screen.getByText('waited 1.8s')).toBeInTheDocument();
    expect(screen.getByText('[older output omitted from this tail]')).toBeInTheDocument();
    expect(screen.getByText('[final line still streaming — no newline yet]')).toBeInTheDocument();
    expect(screen.getByText('partial')).toBeInTheDocument();
    const log = screen.getByRole('log');
    expect(log).toBeInTheDocument();
    expect(log.className).toContain('bash-output-viewport');
    expect(screen.getByText('✓ src/components/MessageComponents.test.tsx (68 tests)')).toBeInTheDocument();
    expect(screen.getByText('watching for file changes')).toBeInTheDocument();
  });

  it('preserves every returned line in finalized full-density bash output', () => {
    const lines = Array.from({ length: 12 }, (_, offset) => ({ offset, bytes: `line ${offset}` }));
    const agent = agentMessage('agent-bash-all-lines', [{
      type: 'tool_use', id: 'tool-bash-all-lines', name: 'bash', input: { op: 'peek', handle: 'b-all' },
    }]);
    const result = toolMessage('tool-bash-all-lines', JSON.stringify({
      status: 'running', handle: 'b-all', truncated_before: false, lines,
    }), 2);

    render(
      <MemoryRouter>
        <AgentMessage message={agent} toolResults={new Map([['tool-bash-all-lines', result]])} />
      </MemoryRouter>,
    );

    expect(screen.getByText('line 0')).toBeInTheDocument();
    expect(screen.getByText('line 11')).toBeInTheDocument();
    expect(screen.queryByText('[older output omitted from this tail]')).not.toBeInTheDocument();
  });

  it('renders tombstone exit metadata and final duration in typed bash output', () => {
    const agent = agentMessage('agent-bash-tombstone', [
      {
        type: 'tool_use',
        id: 'tool-bash',
        name: 'bash',
        input: { op: 'peek', handle: 'b-24', lines: 20 },
      },
    ]);
    const result = toolMessage('tool-bash', JSON.stringify({
      status: 'tombstoned',
      final_cause: 'exited normally',
      handle: 'b-24',
      exit_code: 17,
      duration_ms: 30000,
      lines: [{ offset: 1, bytes: ' archived output retained for inspection' }],
    }), 2);

    render(
      <MemoryRouter>
        <AgentMessage
          message={agent}
          toolResults={new Map([['tool-bash', result]])}
          onOpenFile={undefined}
          forceExpandedText={false}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('tombstoned · exited normally')).toBeInTheDocument();
    expect(screen.getByText('exit 17')).toBeInTheDocument();
    expect(screen.getByText('ran 30s')).toBeInTheDocument();
  });

  it('shows a diagnostic when a historical tool_use has no paired result', () => {
    const agent = agentMessage('agent-missing-result', [
      { type: 'tool_use', id: 'tool-read', name: 'read_file', input: { path: 'missing.md' } },
    ]);

    render(
      <MemoryRouter>
        <AgentMessage
          message={agent}
          toolResults={new Map()}
          onOpenFile={undefined}
          isLatestAgentMessage={false}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('result not received')).toBeInTheDocument();
  });

  it('does not leave any screenshot-style multi-tool cards in live elapsed state once their results are visible', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-01-01T00:00:24Z'));

    const startedAtMs = Date.parse('2026-01-01T00:00:00Z');
    const agent = agentMessage('agent-multi-tool-timer', [
      {
        type: 'text',
        text: 'The sandbox remaps ~, so I will inspect the worktree.',
      },
      {
        type: 'tool_use',
        id: 'tool-bash-list',
        name: 'bash',
        input: { op: 'run', cmd: 'ls -la /Users/scottopell/dev | sort | head -250', wait_seconds: 10 },
      },
      {
        type: 'tool_use',
        id: 'tool-bash-find',
        name: 'bash',
        input: { op: 'run', cmd: "find . -maxdepth 5 -iname '*spear*' -print", wait_seconds: 10 },
      },
      {
        type: 'text',
        text: 'I found the v2 repo files and will inspect SPEARS.md.',
      },
      {
        type: 'tool_use',
        id: 'tool-read-root',
        name: 'read_file',
        input: { path: '/Users/scottopell/dev/spears/SPEARS.md' },
      },
      {
        type: 'tool_use',
        id: 'tool-read-range',
        name: 'read_file',
        input: { path: 'SPEARS.md', offset: 1, limit: 240 },
      },
    ]);
    agent.display_data = {
      tool_starts: {
        'tool-bash-list': startedAtMs,
        'tool-bash-find': startedAtMs,
        'tool-read-root': Date.parse('2026-01-01T00:00:13Z'),
        'tool-read-range': Date.parse('2026-01-01T00:00:13Z'),
      },
    };

    const bashList = toolMessage('tool-bash-list', JSON.stringify({ status: 'exited', exit_code: 0, duration_ms: 2400, lines: [] }), 2);
    bashList.display_data = { duration_ms: 2400 };
    const bashFind = toolMessage('tool-bash-find', JSON.stringify({ status: 'exited', exit_code: 0, duration_ms: 2450, lines: [] }), 3);
    bashFind.display_data = { duration_ms: 2450 };
    const readRoot = toolMessage('tool-read-root', '1 # spEARS\n2\n3 spEARS (Simple Project with Agentic Requirements Syntax)\n4 more\n5 more\n6 more', 4);
    readRoot.display_data = { duration_ms: 1100 };
    const readRange = toolMessage('tool-read-range', 'SPEARS.md:1–240', 5);
    readRange.display_data = { duration_ms: 1120 };

    const units = buildRenderUnits({
      messages: [agent, bashList, bashFind, readRoot, readRange],
      pendingMessages: [],
      convState: {
        type: 'tool_executing',
        current_tool: { id: 'tool-read-range', name: 'read_file', input: { path: 'SPEARS.md', offset: 1, limit: 240 } },
        remaining_tools: [],
      },
      streamingHandle: null,
    });
    const turn = units.historicalUnits.find((u) => u.kind === 'agent_turn');
    if (!turn || turn.kind !== 'agent_turn') throw new Error('missing agent turn');

    render(
      <MemoryRouter>
        <AgentMessage
          message={turn.agent}
          toolResults={turn.toolResultsByUseId}
          onOpenFile={undefined}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('The sandbox remaps ~, so I will inspect the worktree.')).toBeInTheDocument();
    expect(screen.getByText('I found the v2 repo files and will inspect SPEARS.md.')).toBeInTheDocument();
    expect(document.querySelector('[data-tool-id="tool-read-root"]')).toHaveTextContent('# spEARS');
    expect(screen.getByText(/SPEARS\.md:1–240/)).toBeInTheDocument();
    expect(document.querySelectorAll('.tool-block')).toHaveLength(4);
    expect(document.querySelectorAll('.tool-block-status.success')).toHaveLength(4);
    expect(document.querySelectorAll('.tool-block-duration')).toHaveLength(4);
    expect(document.querySelector('.tool-block-elapsed')).toBeNull();
    expect(screen.queryByText('• 24s')).not.toBeInTheDocument();
    expect(screen.queryByText('• 11s')).not.toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });

    expect(document.querySelector('.tool-block-elapsed')).toBeNull();
    expect(screen.queryByText('• 54s')).not.toBeInTheDocument();
    expect(screen.queryByText('• 41s')).not.toBeInTheDocument();
  });

  it('renders completed and failed tool results with explicit status states', () => {
    const completed = toolMessage('tool-ok', 'done', 2);
    completed.display_data = { duration_ms: 800 };
    const failed: Message = {
      event_presentation: null,
      message_id: 'tool-tool-fail',
      sequence_id: 3,
      conversation_id: 'agent-1',
      message_type: 'tool',
      content: { tool_use_id: 'tool-fail', error: 'boom', is_error: true },
      display_data: { duration_ms: 1200 },
      created_at: '2026-01-01T00:00:01Z',
    };

    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-tool-statuses', [
            { type: 'tool_use', id: 'tool-ok', name: 'read_file', input: { path: 'ok.txt' } },
            { type: 'tool_use', id: 'tool-fail', name: 'bash', input: { op: 'run', cmd: 'false' } },
          ])}
          toolResults={new Map([
            ['tool-ok', completed],
            ['tool-fail', failed],
          ])}
          onOpenFile={undefined}
        />
      </MemoryRouter>,
    );

    expect(document.querySelector('[data-tool-id="tool-ok"] .tool-block-status.success')).not.toBeNull();
    expect(document.querySelector('[data-tool-id="tool-fail"] .tool-block-status.error')).not.toBeNull();
    expect(document.querySelector('[data-tool-id="tool-ok"]')).toHaveTextContent('done');
    expect(screen.getByText('boom')).toBeInTheDocument();
  });
});

describe('message copy affordances', () => {
  beforeEach(() => {
    vi.mocked(copyToClipboard).mockClear();
  });

  it('copies finalized user messages from the mobile copy button', async () => {
    render(
      <UserMessage
        message={{
          event_presentation: null,
          message_id: 'user-copy',
          origin: { kind: 'user_api' },
          sequence_id: 1,
          conversation_id: 'agent-1',
          message_type: 'user',
          content: { text: 'Please summarize `src/main.rs`.' },
          display_data: null,
          created_at: '2026-01-01T00:00:00Z',
        }}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Copy input message' }));

    await waitFor(() => {
      expect(copyToClipboard).toHaveBeenCalledWith('Please summarize `src/main.rs`.', expect.any(AbortSignal));
    });
  });

  it('keeps user message status grouped with metadata instead of copy actions', () => {
    const { container } = render(
      <UserMessage
        message={{
          event_presentation: null,
          message_id: 'user-layout',
          sequence_id: 1,
          conversation_id: 'agent-1',
          message_type: 'user',
          content: { text: 'Great, push and open a PR please' },
          origin: { kind: 'user_api' },
          display_data: null,
          created_at: '2026-01-01T00:00:00Z',
        }}
      />,
    );

    const meta = container.querySelector('.message-header-meta');
    const actions = container.querySelector('.message-header-actions');

    expect(meta?.querySelector('.message-status.sent')).toBeInTheDocument();
    expect(actions?.querySelector('.message-status.sent')).not.toBeInTheDocument();
    expect(actions?.querySelector('.message-mobile-copy')).toBeInTheDocument();
  });

  it('copies finalized agent text blocks as markdown from the mobile copy button', async () => {
    const message = agentMessage('agent-copy', [
      { type: 'text', text: 'First **markdown** block.' },
      { type: 'tool_use', id: 'tool-1', name: 'bash', input: { cmd: 'pwd' } },
      { type: 'text', text: 'Second block.' },
    ]);

    render(
      <MemoryRouter>
        <AgentMessage
          message={message}
          toolResults={new Map()}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Copy Phoenix message' }));

    await waitFor(() => {
      expect(copyToClipboard).toHaveBeenCalledWith('First **markdown** block.\n\nSecond block.', expect.any(AbortSignal));
    });
  });

  it('does not render a message copy button when extracted markdown is empty', () => {
    render(
      <MemoryRouter>
        <UserMessage
          message={{
            event_presentation: null,
            message_id: 'user-attachment-only',
            sequence_id: 1,
            conversation_id: 'agent-1',
            message_type: 'user',
            content: {
              text: '',
              files: [{ original_name: 'notes.txt', size_bytes: 12, stored_path: '/tmp/notes.txt', media_type: 'text/plain' }],
            },
            display_data: null,
            created_at: '2026-01-01T00:00:00Z',
          }}
        />
        <AgentMessage
          message={agentMessage('agent-tool-only', [
            { type: 'tool_use', id: 'tool-1', name: 'bash', input: { cmd: 'pwd' } },
          ])}
          toolResults={new Map()}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );

    expect(screen.queryByRole('button', { name: 'Copy input message' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Copy Phoenix message' })).not.toBeInTheDocument();
  });

  it('renders continuation message copy controls in a non-overlapping row', () => {
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-continuation-copy', [
            { type: 'text', text: 'Continuation text starts immediately.' },
          ])}
          toolResults={new Map()}
          onOpenFile={vi.fn()}
          isFirstInTurn={false}
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('button', { name: 'Copy Phoenix message' })).toBeInTheDocument();
    expect(container.querySelector('.assistant-message-toolbar--continuation')).toBeInTheDocument();
    expect(container.querySelector('.message-mobile-copy-floating')).not.toBeInTheDocument();
  });

  it('keeps message context-menu markdown copy aligned with the mobile copy value', async () => {
    const message = agentMessage('agent-context-copy', [
      { type: 'text', text: 'Context **markdown**.' },
      { type: 'tool_use', id: 'tool-1', name: 'bash', input: { cmd: 'pwd' } },
      { type: 'text', text: 'More markdown.' },
    ], 14);

    render(
      <MemoryRouter>
        <div id="messages">
          <AgentMessage
            message={message}
            toolResults={new Map()}
            onOpenFile={vi.fn()}
          />
        </div>
        <MessageContextMenu messages={[message]} />
      </MemoryRouter>,
    );

    fireEvent.contextMenu(screen.getByText(/Context/), { clientX: 20, clientY: 30 });
    fireEvent.click(screen.getByRole('button', { name: 'Copy as Markdown' }));

    await waitFor(() => {
      expect(copyToClipboard).toHaveBeenCalledWith('Context **markdown**.\n\nMore markdown.');
    });
  });

  it('opens message markdown in the sidepanel from the context menu', () => {
    const message = agentMessage('agent-open-sidepanel', [
      { type: 'text', text: 'Long **proposal**.' },
    ], 15);
    const opened: Array<{ sequenceId: number; presentation: string; messageId?: string }> = [];
    const handler = (event: Event) => {
      opened.push((event as CustomEvent<{ sequenceId: number; presentation: string }>).detail);
    };
    window.addEventListener(OPEN_MESSAGE_VIEWER_EVENT, handler);
    try {
      render(
        <MemoryRouter>
          <div id="messages">
            <AgentMessage
              message={message}
              toolResults={new Map()}
              onOpenFile={vi.fn()}
            />
          </div>
          <MessageContextMenu messages={[message]} />
        </MemoryRouter>,
      );

      fireEvent.contextMenu(screen.getByText(/Long/), { clientX: 20, clientY: 30 });
      expect(screen.queryByRole('button', { name: 'Open in fullscreen' })).not.toBeInTheDocument();
      fireEvent.click(screen.getByRole('button', { name: 'Open in sidepanel' }));

      expect(opened).toEqual([{ sequenceId: 15, messageId: 'agent-open-sidepanel', presentation: 'pane' }]);
      expect(screen.queryByRole('button', { name: 'Open in sidepanel' })).not.toBeInTheDocument();
    } finally {
      window.removeEventListener(OPEN_MESSAGE_VIEWER_EVENT, handler);
    }
  });

  it('opens message markdown directly in fullscreen when the layout supports it', () => {
    const message = agentMessage('agent-open-fullscreen', [
      { type: 'text', text: 'Focused **proposal**.' },
    ], 18);
    const opened: Array<{ sequenceId: number; presentation: string; messageId?: string }> = [];
    const handler = (event: Event) => {
      opened.push((event as CustomEvent<{ sequenceId: number; presentation: string }>).detail);
    };
    window.addEventListener(OPEN_MESSAGE_VIEWER_EVENT, handler);
    try {
      render(
        <MemoryRouter>
          <div id="messages">
            <AgentMessage
              message={message}
              toolResults={new Map()}
              onOpenFile={vi.fn()}
            />
          </div>
          <MessageContextMenu messages={[message]} enableMessageFullscreen />
        </MemoryRouter>,
      );

      fireEvent.contextMenu(screen.getByText(/Focused/), { clientX: 20, clientY: 30 });
      expect(screen.getByRole('button', { name: 'Open in sidepanel' })).toBeInTheDocument();
      fireEvent.click(screen.getByRole('button', { name: 'Open in fullscreen' }));

      expect(opened).toEqual([{ sequenceId: 18, messageId: 'agent-open-fullscreen', presentation: 'fullscreen' }]);
      expect(screen.queryByRole('button', { name: 'Open in fullscreen' })).not.toBeInTheDocument();
    } finally {
      window.removeEventListener(OPEN_MESSAGE_VIEWER_EVENT, handler);
    }
  });

  it('does not offer sidepanel or fullscreen open when the message has no markdown text', () => {
    const message = agentMessage('agent-tool-only-menu', [
      { type: 'tool_use', id: 'tool-1', name: 'bash', input: { cmd: 'pwd' } },
    ], 16);

    render(
      <MemoryRouter>
        <div id="messages">
          <AgentMessage
            message={message}
            toolResults={new Map()}
            onOpenFile={vi.fn()}
          />
        </div>
        <MessageContextMenu messages={[message]} enableMessageFullscreen />
      </MemoryRouter>,
    );

    fireEvent.contextMenu(screen.getByText('$ pwd'), { clientX: 20, clientY: 30 });

    expect(screen.queryByRole('button', { name: 'Open in sidepanel' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Open in fullscreen' })).not.toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Copy command' }).length).toBeGreaterThan(0);
  });

  it('does not offer sidepanel open when disabled for read-only surfaces', () => {
    const message = agentMessage('agent-read-only-menu', [
      { type: 'text', text: 'Read-only **proposal**.' },
    ], 17);

    render(
      <MemoryRouter>
        <div id="messages">
          <AgentMessage
            message={message}
            toolResults={new Map()}
            onOpenFile={vi.fn()}
          />
        </div>
        <MessageContextMenu messages={[message]} enableMessageSidepanel={false} />
      </MemoryRouter>,
    );

    fireEvent.contextMenu(screen.getByText(/Read-only/), { clientX: 20, clientY: 30 });

    expect(screen.queryByRole('button', { name: 'Open in sidepanel' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Open in fullscreen' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Copy as Markdown' })).toBeInTheDocument();
  });
});

describe('agent Markdown find activation', () => {
  it('maps rendered-text offsets back to raw Markdown source before highlighting', () => {
    const sourceText = 'Read **bold docs** at [the guide](https://example.test/hidden).';
    const renderedText = 'Read bold docs at the guide.';
    const start = renderedText.indexOf('guide');
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-markdown-find', [{ type: 'text', text: sourceText }])}
          toolResults={new Map()}
          activeHighlight={{ owner: 'agent-text', fragmentId: 'agent-text-0', start, end: start + 'guide'.length }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('[data-fragment-id="agent-text-0"] .viewer-find-inline-match--active')?.textContent).toBe('guide');
    expect(container.querySelector('[data-fragment-id="agent-text-0"]')?.textContent).toBe('Read bold docs at the guide.');
    expect(container.querySelector('[data-fragment-id="agent-text-0"] a')).toHaveAttribute('href', 'https://example.test/hidden');
    expect(container.querySelector('[data-fragment-id="agent-text-0"] strong')).toHaveTextContent('bold docs');
  });

  it('preserves list structure while highlighting a rendered Markdown item', () => {
    const sourceText = '- first item\n- second **target** item';
    const renderedText = 'first item\nsecond target item';
    const start = renderedText.indexOf('target');
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-markdown-list-find', [{ type: 'text', text: sourceText }])}
          toolResults={new Map()}
          activeHighlight={{ owner: 'agent-text', fragmentId: 'agent-text-0', start, end: start + 'target'.length }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelectorAll('[data-fragment-id="agent-text-0"] li')).toHaveLength(2);
    expect(container.querySelector('[data-fragment-id="agent-text-0"] strong')).toHaveTextContent('target');
    expect(container.querySelector('[data-fragment-id="agent-text-0"] .viewer-find-inline-match--active')).toHaveTextContent('target');
  });

  it('does not corrupt fenced code while its searched fragment is active', () => {
    const sourceText = '```ts\nconst target = 1;\n```';
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-markdown-code-find', [{ type: 'text', text: sourceText }])}
          toolResults={new Map()}
          activeHighlight={{ owner: 'agent-text', fragmentId: 'agent-text-0', start: 6, end: 12 }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('[data-fragment-id="agent-text-0"]')).toHaveTextContent('const target = 1;');
    expect(container.querySelector('[data-fragment-id="agent-text-0"]')).not.toHaveTextContent('[object Object]');
  });

  it('maps prose highlights after excluded fenced code using search offsets', () => {
    const sourceText = '```ts\nalpha\n```\n\nbeta target';
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-markdown-after-code-find', [{ type: 'text', text: sourceText }])}
          toolResults={new Map()}
          activeHighlight={{ owner: 'agent-text', fragmentId: 'agent-text-0', start: 5, end: 11 }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('.viewer-find-inline-match--active')).toHaveTextContent('target');
  });
});

describe('TerminalToolResultHighlight', () => {
  it('caps large active output around the match', () => {
    const semanticText = `${'a'.repeat(8_000)}needle${'b'.repeat(8_000)}`;
    const start = semanticText.indexOf('needle');
    const { container } = render(
      <TerminalToolResultHighlight
        semanticText={semanticText}
        fragmentId="terminal-result"
        activeHighlight={{ fragmentId: 'terminal-result', start, end: start + 6 }}
      />,
    );

    expect(container.querySelector('pre')?.textContent?.length).toBeLessThan(5_100);
    expect(container.querySelector('.viewer-find-inline-match--active')).toHaveTextContent('needle');
  });
});

describe('ordinary message find highlighting', () => {
  it('marks the exact active occurrence in a user message fragment', () => {
    const message = { ...agentMessage('user-find', []), message_type: 'user', content: { text: 'visible alpha message' } } as Message;
    const { container } = render(
      <MemoryRouter>
        <UserMessage
          message={message}
          activeHighlight={{ owner: 'message-text', fragmentId: 'message-text', start: 8, end: 13 }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('[data-fragment-id="message-text"] .viewer-find-inline-match--active')?.textContent).toBe('alpha');
  });

  it('marks attachment matches in the owned filename chip', () => {
    const message = {
      ...agentMessage('user-file-find', []),
      message_type: 'user',
      content: { text: 'body', files: [{ original_name: 'alpha-report.txt', size_bytes: 12 }] },
    } as Message;
    const { container } = render(
      <MemoryRouter>
        <UserMessage
          message={message}
          activeHighlight={{ owner: 'message-attachment', fragmentId: 'message-attachment-0', start: 0, end: 5 }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('[data-fragment-id="message-attachment-0"] .viewer-find-inline-match--active')?.textContent).toBe('alpha');
  });
});

describe('skill command rendering', () => {
  it('renders slash-command user messages as a flat command chip with normal args', () => {
    render(
      <UserMessage
        message={{
          event_presentation: null,
          message_id: 'user-skill',
          sequence_id: 1,
          conversation_id: 'agent-1',
          message_type: 'user',
          content: { text: '/dogfood http://localhost:8042' },
          display_data: null,
          created_at: '2026-01-01T00:00:00Z',
        }}
      />,
    );

    expect(screen.getByText('dogfood')).toHaveClass('skill-command-name');
    expect(screen.getByText('http://localhost:8042')).toHaveClass('skill-command-args');
    expect(document.querySelector('.skill-command-chip')).not.toBeNull();
  });

  it('renders skill tool calls with matching chip, source, and snippet', () => {
    const onOpenFile = vi.fn();
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-skill', [{
            type: 'tool_use',
            id: 'tool-skill',
            name: 'skill',
            input: { skill_name: 'agent-browser', args: 'http://localhost:8042' },
          }])}
          toolResults={new Map([
            ['tool-skill', toolMessage(
              'tool-skill',
              'Base directory for this skill: /Users/test/.claude/skills/agent-browser\n# Browser Automation with agent-browser\nMore content',
            )],
          ])}
          onOpenFile={onOpenFile}
        />
      </MemoryRouter>,
    );

    expect(screen.queryByText('skill invocation')).not.toBeInTheDocument();
    expect(screen.getByText('agent-browser')).toHaveClass('skill-command-name');
    expect(screen.getByText('http://localhost:8042')).toHaveClass('skill-command-args');
    expect(screen.getByText('loaded')).toHaveClass('skill-tool-status');
    const sourceButton = screen.getByRole('button', { name: 'SKILL.md' });
    expect(sourceButton).toHaveClass('skill-source-link');
    fireEvent.click(sourceButton);
    expect(onOpenFile).toHaveBeenCalledWith('/Users/test/.claude/skills/agent-browser/SKILL.md', new Set(), 0);
    expect(screen.getByText('Browser Automation with agent-browser')).toHaveClass('skill-tool-snippet');
  });

  it('marks active skill input text through the skill renderer', () => {
    const inputText = '/agent-browser http://localhost:8042';
    const start = inputText.indexOf('agent-browser');
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-skill-input-find', [{
            type: 'tool_use', id: 'tool-skill-input-find', name: 'skill', input: { skill_name: 'agent-browser', args: 'http://localhost:8042' },
          }])}
          toolResults={new Map()}
          onOpenFile={undefined}
          activeHighlight={{ owner: 'tool-input', toolUseId: 'tool-skill-input-find', fragmentId: 'tool-use-input', start, end: start + 'agent-browser'.length }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('[data-fragment-id="tool-use-input"] .viewer-find-inline-match--active')?.textContent).toBe('agent-browser');
  });

  it('marks active skill result text through the skill renderer', () => {
    const resultText = 'Base directory for this skill: /tmp/skill\n# Unique skill token';
    const fragmentId = 'skill-result-visible';
    const visibleResult = '/tmp/skill/SKILL.md\nUnique skill token';
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-skill-find', [{
            type: 'tool_use', id: 'tool-skill-find', name: 'skill', input: { skill_name: 'demo' },
          }])}
          toolResults={new Map([['tool-skill-find', toolMessage('tool-skill-find', resultText)]])}
          onOpenFile={undefined}
          activeHighlight={{
            owner: 'tool-result',
            toolUseId: 'tool-skill-find',
            fragmentId,
            start: visibleResult.indexOf('Unique'),
            end: visibleResult.indexOf('Unique') + 'Unique'.length,
          }}
        />
      </MemoryRouter>,
    );
    expect(container.querySelector('.viewer-find-inline-match--active')?.textContent).toBe('Unique');
  });
});

describe('agent message file paths', () => {
  beforeEach(() => {
    vi.mocked(copyToClipboard).mockClear();
  });

  it('opens a file path on left click', () => {
    const onOpenFile = vi.fn();
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-path-click', [{
            type: 'text',
            text: 'Open src/main.rs for details.',
          }])}
          toolResults={new Map()}
          onOpenFile={onOpenFile}
          filePathRootDir="/repo/project"
        />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByRole('button', { name: 'src/main.rs' }));

    expect(onOpenFile).toHaveBeenCalledWith('src/main.rs', new Set(), 0);
  });

  it('opens a raw dot-relative file path on left click', () => {
    const onOpenFile = vi.fn();
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-dot-relative-file-click', [{
            type: 'text',
            text: 'Review ./specs/AUTHORING.md before editing.',
          }])}
          toolResults={new Map()}
          onOpenFile={onOpenFile}
        />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByRole('button', { name: './specs/AUTHORING.md' }));
    expect(onOpenFile).toHaveBeenCalledWith('./specs/AUTHORING.md', new Set(), 0);
  });

  it('copies absolute and relative paths from the file path context menu', () => {
    const onOpenFile = vi.fn();
    render(
      <MemoryRouter>
        <div id="messages">
          <AgentMessage
            message={agentMessage('agent-msg-path-menu', [{
              type: 'text',
              text: 'Open `src/main.rs` and /repo/project/ui/src/App.tsx next.',
            }])}
            toolResults={new Map()}
            onOpenFile={onOpenFile}
            filePathRootDir="/repo/project/"
          />
        </div>
        <FilePathContextMenu />
      </MemoryRouter>,
    );

    fireEvent.contextMenu(screen.getByRole('button', { name: 'src/main.rs' }), {
      clientX: 20,
      clientY: 30,
    });
    fireEvent.click(screen.getByRole('button', { name: 'Copy absolute path' }));
    expect(copyToClipboard).toHaveBeenLastCalledWith('/repo/project/src/main.rs');

    fireEvent.contextMenu(screen.getByRole('button', { name: '/repo/project/ui/src/App.tsx' }), {
      clientX: 20,
      clientY: 30,
    });
    fireEvent.click(screen.getByRole('button', { name: 'Copy relative path' }));
    expect(copyToClipboard).toHaveBeenLastCalledWith('ui/src/App.tsx');
  });

  it('reattaches path handling after the messages scroller is replaced', () => {
    render(<FilePathContextMenu />);

    const oldScroller = document.createElement('div');
    oldScroller.id = 'messages';
    oldScroller.innerHTML = '<span role="button" tabindex="0" class="file-path-link" data-file-path="src/old.ts" data-file-absolute-path="/repo/project/src/old.ts" data-file-relative-path="src/old.ts">src/old.ts</span>';
    document.body.appendChild(oldScroller);

    oldScroller.remove();
    const newScroller = document.createElement('div');
    newScroller.id = 'messages';
    newScroller.innerHTML = '<span role="button" tabindex="0" class="file-path-link" data-file-path="src/new.ts" data-file-absolute-path="/repo/project/src/new.ts" data-file-relative-path="src/new.ts">src/new.ts</span>';
    document.body.appendChild(newScroller);

    fireEvent.contextMenu(screen.getByRole('button', { name: 'src/new.ts' }), {
      clientX: 20,
      clientY: 30,
    });

    expect(screen.getByRole('button', { name: 'Copy absolute path' })).toBeInTheDocument();
    newScroller.remove();
  });

  it('closes the message context menu when opening the file path menu', () => {
    const message = agentMessage('agent-msg-overlap', [{
      type: 'text',
      text: 'Plain text before src/main.rs then.',
    }], 18);

    render(
      <MemoryRouter>
        <div id="messages">
          <AgentMessage
            message={message}
            toolResults={new Map()}
            onOpenFile={vi.fn()}
            filePathRootDir="/repo/project"
          />
        </div>
        <FilePathContextMenu />
        <MessageContextMenu messages={[message]} />
      </MemoryRouter>,
    );

    fireEvent.contextMenu(screen.getByText(/Plain text before/), {
      clientX: 20,
      clientY: 30,
    });
    expect(screen.getByRole('button', { name: 'Copy as Markdown' })).toBeInTheDocument();

    fireEvent.contextMenu(screen.getByRole('button', { name: 'src/main.rs' }), {
      clientX: 40,
      clientY: 50,
    });

    expect(screen.getByRole('button', { name: 'Copy absolute path' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Copy as Markdown' })).not.toBeInTheDocument();
  });

  it('keeps the message context menu available for non-path message text', () => {
    const message = agentMessage('agent-msg-context', [{
      type: 'text',
      text: 'Plain message text with src/main.rs nearby.',
    }], 17);

    render(
      <MemoryRouter>
        <div id="messages">
          <AgentMessage
            message={message}
            toolResults={new Map()}
            onOpenFile={vi.fn()}
            filePathRootDir="/repo/project"
          />
        </div>
        <FilePathContextMenu />
        <MessageContextMenu messages={[message]} />
      </MemoryRouter>,
    );

    fireEvent.contextMenu(screen.getByText(/Plain message text/), {
      clientX: 20,
      clientY: 30,
    });

    expect(screen.getByRole('button', { name: 'Copy as Markdown' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Copy absolute path' })).not.toBeInTheDocument();
  });
});


describe('conversation markdown links', () => {
  it('opens a dot-relative Markdown file href through the conversation file viewer', () => {
    const onOpenFile = vi.fn();
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-markdown-file-link', [{
            type: 'text',
            text: 'Review [AUTHORING.md](./specs/AUTHORING.md) before editing.',
          }])}
          toolResults={new Map()}
          onOpenFile={onOpenFile}
          filePathRootDir="/repo/project"
        />
      </MemoryRouter>,
    );

    const fileLink = screen.getByRole('button', { name: 'AUTHORING.md' });
    expect(fileLink).not.toHaveAttribute('href');
    expect(fileLink).not.toHaveAttribute('target');
    fireEvent.click(fileLink);

    expect(onOpenFile).toHaveBeenCalledWith('./specs/AUTHORING.md', new Set(), 0);
    expect(fileLink).toHaveAttribute('data-file-absolute-path', '/repo/project/specs/AUTHORING.md');
  });

  it('opens a project-relative Markdown file href through the conversation file viewer', () => {
    const onOpenFile = vi.fn();
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-project-file-link', [{
            type: 'text',
            text: 'Review [the guide](specs/AUTHORING.md).',
          }])}
          toolResults={new Map()}
          onOpenFile={onOpenFile}
        />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByRole('button', { name: 'the guide' }));
    expect(onOpenFile).toHaveBeenCalledWith('specs/AUTHORING.md', new Set(), 0);
  });

  it('does not classify fragments or extensionless relative web routes as files', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-relative-web-links', [{
            type: 'text',
            text: '[section](#details) and [settings](settings/profile)',
          }])}
          toolResults={new Map()}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('link', { name: 'section' })).toHaveAttribute('href', '#details');
    expect(screen.getByRole('link', { name: 'settings' })).toHaveAttribute('href', 'settings/profile');
    expect(screen.queryByRole('button', { name: /section|settings/ })).not.toBeInTheDocument();
  });
  it('keeps finalized app-local conversation citations in the current browsing context', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-app-link', [{
            type: 'text',
            text: 'See [source message](/c/source#message-message-id).',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    const link = screen.getByRole('link', { name: 'source message' });
    expect(link).toHaveAttribute('href', '/c/source#message-message-id');
    expect(link).not.toHaveAttribute('target');
  });

  it('opens finalized agent Markdown links in a new tab with safe rel attributes', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-markdown-link', [{
            type: 'text',
            text: 'Review [PR 123](https://github.com/acme/repo/pull/123) before merging.',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    const link = screen.getByRole('link', { name: 'PR 123' });
    expect(link).toHaveAttribute('href', 'https://github.com/acme/repo/pull/123');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
  });

  it('keeps finalized agent plain URL auto-links opening in a new tab', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-auto-link', [{
            type: 'text',
            text: 'Plain URL: https://github.com/acme/repo/pull/456',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    const link = screen.getByRole('link', { name: 'https://github.com/acme/repo/pull/456' });
    expect(link).toHaveAttribute('href', 'https://github.com/acme/repo/pull/456');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
  });

  it('renders finalized agent local Markdown images through the preview allowlist path', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-local-image', [{
            type: 'text',
            text: 'Preview:\n\n![file-tree-dark-single-slot](ui/qa-artifacts/grounding-panel/file-tree-dark-single-slot.png)',
          }])}
          toolResults={new Map()}
          filePathRootDir="/repo/project"
        />
      </MemoryRouter>,
    );

    const image = screen.getByRole('img', { name: 'file-tree-dark-single-slot' });
    expect(image).toHaveAttribute(
      'src',
      '/preview/repo/project/ui/qa-artifacts/grounding-panel/file-tree-dark-single-slot.png',
    );
    expect(image).toHaveClass('conversation-markdown-image');
    expect(image).toHaveAttribute('loading', 'lazy');
  });

  it('renders finalized browser screenshot attachment images through the bounded preview path', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-screenshot-attachment', [{
            type: 'text',
            text: '![New conversation](attachment:///tmp/phoenix-screenshot-300d30a2-b105-4ebb-87d0-7222336b9197.png)',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('img', { name: 'New conversation' })).toHaveAttribute(
      'src',
      '/preview/tmp/phoenix-screenshot-300d30a2-b105-4ebb-87d0-7222336b9197.png',
    );
  });

  it('rejects arbitrary attachment image paths', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-unsafe-attachment', [{
            type: 'text',
            text: '![secret](attachment:///tmp/secret.png)',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('img', { name: 'secret' })).toHaveAttribute('src', '');
  });

  it('keeps finalized agent remote Markdown image URLs unchanged', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-remote-image', [{
            type: 'text',
            text: '![remote screenshot](https://example.com/screenshot.png)',
          }])}
          toolResults={new Map()}
          filePathRootDir="/repo/project"
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('img', { name: 'remote screenshot' })).toHaveAttribute(
      'src',
      'https://example.com/screenshot.png',
    );
  });

  it('preserves percent-escaped finalized agent local Markdown image paths', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-escaped-image', [{
            type: 'text',
            text: '![escaped screenshot](ui/qa-artifacts/Screenshot%202026.png)',
          }])}
          toolResults={new Map()}
          filePathRootDir="/repo/project"
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('img', { name: 'escaped screenshot' })).toHaveAttribute(
      'src',
      '/preview/repo/project/ui/qa-artifacts/Screenshot%202026.png',
    );
  });

  it('keeps already-preview Markdown image URLs unchanged', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-preview-image', [{
            type: 'text',
            text: '![preview screenshot](/preview/repo/project/shot.png)',
          }])}
          toolResults={new Map()}
          filePathRootDir="/repo/project"
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('img', { name: 'preview screenshot' })).toHaveAttribute(
      'src',
      '/preview/repo/project/shot.png',
    );
  });

  it('keeps safe data image URLs through ReactMarkdown sanitization', () => {
    const dataUrl = 'data:image/png;base64,iVBORw0KGgo=';
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-data-image', [{
            type: 'text',
            text: `![data screenshot](${dataUrl})`,
          }])}
          toolResults={new Map()}
          filePathRootDir="/repo/project"
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('img', { name: 'data screenshot' })).toHaveAttribute('src', dataUrl);
  });

  it('keeps blob image URLs through ReactMarkdown sanitization', () => {
    const blobUrl = 'blob:http://localhost/screenshot-id';
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-blob-image', [{
            type: 'text',
            text: `![blob screenshot](${blobUrl})`,
          }])}
          toolResults={new Map()}
          filePathRootDir="/repo/project"
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('img', { name: 'blob screenshot' })).toHaveAttribute('src', blobUrl);
  });

  it('does not leave no-root local Markdown image paths as browser-relative URLs', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-no-root-image', [{
            type: 'text',
            text: '![shared screenshot](ui/qa-artifacts/shared.png)',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('img', { name: 'shared screenshot' })).not.toHaveAttribute('src');
  });

  it('opens streaming agent Markdown links in a new tab with safe rel attributes', async () => {
    render(
      <MemoryRouter>
        <StreamingMessageView buffer={{
          text: 'Streaming [PR 789](https://github.com/acme/repo/pull/789) now.',
          lastSequence: 1,
          startedAt: Date.now(),
          requestId: 'test-req-id',
        }} />
      </MemoryRouter>,
    );

    await waitFor(() => {
      const link = screen.getByRole('link', { name: 'PR 789' });
      expect(link).toHaveAttribute('href', 'https://github.com/acme/repo/pull/789');
      expect(link).toHaveAttribute('target', '_blank');
      expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    });
  });

  it('opens streaming local Markdown links through the same file callback as finalized messages', async () => {
    const onOpenFile = vi.fn();
    render(
      <MemoryRouter>
        <StreamingMessageView
          buffer={{
            text: 'Streaming [AUTHORING.md](./specs/AUTHORING.md) now.',
            lastSequence: 1,
            startedAt: Date.now(),
            requestId: 'test-req-id',
          }}
          rootDir="/repo/project"
          onOpenFile={onOpenFile}
        />
      </MemoryRouter>,
    );

    const fileLink = await screen.findByRole('button', { name: 'AUTHORING.md' });
    expect(fileLink).not.toHaveAttribute('href');
    fireEvent.click(fileLink);
    expect(onOpenFile).toHaveBeenCalledWith('./specs/AUTHORING.md');
  });

  it('renders streaming agent local Markdown images through the preview allowlist path', async () => {
    render(
      <MemoryRouter>
        <StreamingMessageView
          buffer={{
            text: 'Streaming image: ![capture](./ui/qa-artifacts/capture.png)',
            lastSequence: 1,
            startedAt: Date.now(),
            requestId: 'test-req-id',
          }}
          rootDir="/repo/project/"
        />
      </MemoryRouter>,
    );

    await waitFor(() => {
      expect(screen.getByRole('img', { name: 'capture' })).toHaveAttribute(
        'src',
        '/preview/repo/project/ui/qa-artifacts/capture.png',
      );
    });
  });

  it('renders streaming browser screenshot attachment images through the bounded preview path', async () => {
    render(
      <MemoryRouter>
        <StreamingMessageView
          buffer={{
            text: '![Work conversation](attachment:///tmp/phoenix-screenshot-d2b6f83a-d023-441a-90cb-67d9c77dc5fc.png)',
            lastSequence: 1,
            startedAt: Date.now(),
            requestId: 'test-req-id',
          }}
        />
      </MemoryRouter>,
    );

    await waitFor(() => {
      expect(screen.getByRole('img', { name: 'Work conversation' })).toHaveAttribute(
        'src',
        '/preview/tmp/phoenix-screenshot-d2b6f83a-d023-441a-90cb-67d9c77dc5fc.png',
      );
    });
  });
});


describe('markdown table rendering', () => {
  const wideTableMarkdown = [
    '| Alpha | Beta | Gamma | Delta | Epsilon | Zeta |',
    '| --- | --- | --- | --- | --- | --- |',
    '| one | `direct_turn_id` | three | four | five | six |',
  ].join('\n');

  const semanticTableMarkdown = [
    '| Model | Completed | Failed | Min | Median | Max |',
    '| --- | ---: | ---: | ---: | ---: | ---: |',
    '| gpt-5.4-mini | 159 | 0 | 5 s | 30.2 s | 43.1 s |',
    '| gpt-5.6-sol | 138 | 2 | 8 s | 55.2 s | 84.4 s |',
    '',
    '| Status | Detail |',
    '| --- | --- |',
    '| Restart RCA #817 | A qualified candidate needs merge or a concrete intervention before deployment proceeds |',
    '',
    '| Revision | Destination |',
    '| --- | --- |',
    '| `4fd574ee` | `0123456789abcdef0123456789abcdef01234567` |',
    '',
    '| Merge | What it unblocks |',
    '| --- | --- |',
  ].join('\n');

  function expectSemanticTableAnnotations(container: HTMLElement) {
    const wrappers = container.querySelectorAll('.conversation-markdown-table-scroll');
    const tables = container.querySelectorAll('.markdown-table-scroll table');
    expect(wrappers).toHaveLength(4);
    expect([...wrappers].map((wrapper) => wrapper.getAttribute('data-column-count')))
      .toEqual(['6', '2', '2', '2']);
    expect(tables).toHaveLength(4);
    expect(tables[3]!.querySelectorAll('tbody td')).toHaveLength(0);
    expect([...tables[0]!.querySelectorAll('th')].map((cell) => cell.dataset['columnKind']))
      .toEqual(['atomic', 'numeric', 'numeric', 'numeric', 'numeric', 'numeric']);
    expect([...tables[1]!.querySelectorAll('th')].map((cell) => cell.dataset['columnKind']))
      .toEqual(['compact', 'prose']);
    expect(tables[2]!.querySelector('code')?.dataset['tokenKind']).toBe('short-atomic');
    expect(tables[2]!.querySelectorAll('code')[1]?.dataset['tokenKind']).toBe('breakable');
  }

  it('wraps finalized agent message tables in a local horizontal scroll container', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-1', [{ type: 'text', text: wideTableMarkdown }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    const table = screen.getByRole('table');
    const wrapper = table.parentElement;
    expect(wrapper).toHaveClass('markdown-table-scroll');
    expect(wrapper).toHaveClass('conversation-markdown-table-scroll');
    expect(wrapper).toHaveAttribute('data-column-count', '6');
    expect(wrapper?.parentElement).toHaveClass('agent-text-block');

    const inlineCode = screen.getByText('direct_turn_id');
    expect(inlineCode.tagName).toBe('CODE');
    expect(inlineCode.closest('td')).not.toBeNull();
  });

  it('classifies finalized table columns and inline code at the renderer boundary', () => {
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-semantic-table', [{ type: 'text', text: semanticTableMarkdown }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expectSemanticTableAnnotations(container);
  });

  it('keeps finalized agent message task lists enabled for plus and ordered markers', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-tasks', [{
            type: 'text',
            text: '+ [ ] plus task\n1. [x] ordered task',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    const checkboxes = screen.getAllByRole('checkbox');
    expect(checkboxes).toHaveLength(2);
    expect(checkboxes[0]).not.toBeChecked();
    expect(checkboxes[1]).toBeChecked();
  });

  it('keeps finalized agent message strikethrough and email autolinks enabled', () => {
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-inline-gfm', [{
            type: 'text',
            text: 'Contact contact@example.com and ignore ~obsolete~ text.',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByRole('link', { name: 'contact@example.com' })).toHaveAttribute('href', 'mailto:contact@example.com');
    expect(container.querySelector('del')?.textContent).toBe('obsolete');
  });

  it('keeps finalized agent message footnotes enabled when GFM syntax is present', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-footnote', [{
            type: 'text',
            text: 'Phoenix has a note.[^1]\n\n[^1]: Footnote content',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('Footnotes')).toBeInTheDocument();
    expect(screen.getByText('Footnote content')).toBeInTheDocument();
  });

  it('classifies streaming table columns and inline code at the renderer boundary', async () => {
    const { container } = render(
      <MemoryRouter>
        <StreamingMessageView
          buffer={{ text: semanticTableMarkdown, lastSequence: 1, startedAt: Date.now(), requestId: 'semantic-table' }}
        />
      </MemoryRouter>,
    );

    await waitFor(() => expect(container.querySelectorAll('table')).toHaveLength(4));
    expectSemanticTableAnnotations(container);
  });

  it('wraps streaming message tables in a local horizontal scroll container', async () => {
    render(
      <MemoryRouter>
        <StreamingMessageView buffer={{ text: wideTableMarkdown, lastSequence: 1, startedAt: Date.now(), requestId: 'test-req-id' }} />
      </MemoryRouter>,
    );

    await waitFor(() => {
      const table = screen.getByRole('table');
      const wrapper = table.parentElement;
      expect(wrapper).toHaveClass('markdown-table-scroll');
      expect(wrapper).toHaveClass('conversation-markdown-table-scroll');
      expect(wrapper).toHaveAttribute('data-column-count', '6');
      expect(wrapper?.parentElement).toHaveClass('agent-text-block');
    });

    const inlineCode = screen.getByText('direct_turn_id');
    expect(inlineCode.tagName).toBe('CODE');
    expect(inlineCode.closest('td')).not.toBeNull();
  });
});


describe('in-flight tool input find highlighting', () => {
  it('marks the active occurrence in the owned visible input', () => {
    const message = agentMessage('agent-running-tool', [{
      type: 'tool_use',
      id: 'bash-running',
      name: 'bash',
      input: { op: 'run', cmd: 'pnpm test --filter alpha' },
    }]);
    const inputText = '$ pnpm test --filter alpha';
    const start = inputText.indexOf('filter alpha');
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={message}
          toolResults={new Map()}
          activeHighlight={{
            owner: 'tool-input',
            toolUseId: 'bash-running',
            fragmentId: 'tool-use-input',
            start,
            end: start + 'filter alpha'.length,
          }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('[data-tool-id="bash-running"] [data-fragment-id="tool-use-input"] .viewer-find-inline-match--active')?.textContent)
      .toBe('filter alpha');
  });
});

describe('finalized code fence highlighting', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });


  it('renders mermaid fences as diagrams with source controls', async () => {
    const mermaidSource = 'flowchart TD\n  User[Developer] --> Cmd["./dda.py inv"]';

    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-mermaid', [{
            type: 'text',
            text: `\`\`\`mermaid\n${mermaidSource}\n\`\`\``,
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(await screen.findByRole('img', { name: 'Rendered Mermaid' })).toBeInTheDocument();
    expect(mermaid.render).toHaveBeenCalledWith(expect.stringMatching(/^phoenix-mermaid-/), mermaidSource);
    expect(container.querySelector('code.language-mermaid')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Source' }));

    expect(screen.getByText(/flowchart TD/)).toBeInTheDocument();
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Copy Mermaid source' }));
    });
    expect(copyToClipboard).toHaveBeenCalledWith(mermaidSource, expect.any(AbortSignal));
  });


  it('renders short one-line assistant prose fully in compact mode', () => {
    mockDensity = 'compact';

    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-short-prose', [{
            type: 'text',
            text: 'Branch protection requires required checks first, so I’ll enable auto-merge for the approved PR and monitor it.',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('.agent-text-block')).toBeInTheDocument();
    expect(container.querySelector('.agent-text-collapsed')).not.toBeInTheDocument();
  });

  it('renders long one-line assistant prose in full in compact mode', () => {
    mockDensity = 'compact';
    const text = 'A'.repeat(150);

    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-long-preview-prose', [{
            type: 'text',
            text,
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('.agent-text-block')).toHaveTextContent(text);
    expect(container.querySelector('.agent-text-collapsed')).not.toBeInTheDocument();
  });

  it('renders every line of short multi-line assistant prose in compact mode', () => {
    mockDensity = 'compact';

    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-multiline-prose', [{
            type: 'text',
            text: 'First line summary.\n\nSecond line with more detail.',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('.agent-text-block')).toHaveTextContent('First line summary.');
    expect(container.querySelector('.agent-text-block')).toHaveTextContent('Second line with more detail.');
    expect(container.querySelector('.agent-text-collapsed')).not.toBeInTheDocument();
  });

  it('renders compact text fully when forceExpandedText is set', () => {
    mockDensity = 'compact';

    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-force-expanded', [{
            type: 'text',
            text: 'First line summary.\n\nSecond line with more detail.',
          }])}
          toolResults={new Map()}
          forceExpandedText
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('.agent-text-block')).toBeInTheDocument();
    expect(container.querySelector('.agent-text-collapsed')).not.toBeInTheDocument();
  });

  it('renders short mermaid fences in compact mode instead of collapsing them', async () => {
    mockDensity = 'compact';

    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-short-mermaid', [{
            type: 'text',
            text: '```mermaid\nflowchart TD\n  A --> B\n```',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(await screen.findByTestId('mermaid-diagram')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /```mermaid/ })).not.toBeInTheDocument();
    expect(mermaid.render).toHaveBeenCalledWith(expect.stringMatching(/^phoenix-mermaid-/), 'flowchart TD\n  A --> B');
  });

  it('falls back to source when mermaid rendering fails', async () => {
    vi.mocked(mermaid.render).mockRejectedValueOnce(new Error('Parse error on line 2'));

    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-mermaid-error', [{
            type: 'text',
            text: '```mermaid\nnot a diagram\n```',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(await screen.findByText('Mermaid render failed.')).toBeInTheDocument();
    expect(screen.getByText('Parse error on line 2')).toBeInTheDocument();
    expect(screen.getByText('not a diagram')).toBeInTheDocument();
    expect(screen.queryByRole('img', { name: 'Rendered Mermaid' })).not.toBeInTheDocument();
  });

  it('renders readable code immediately and upgrades highlighting during idle time', async () => {
    let idleCallback: (() => void) | undefined;
    const requestIdleCallback = vi.fn((callback: () => void) => {
      idleCallback = callback;
      return 1;
    });
    const cancelIdleCallback = vi.fn();
    vi.stubGlobal('requestIdleCallback', requestIdleCallback);
    vi.stubGlobal('cancelIdleCallback', cancelIdleCallback);

    const { container, unmount } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-msg-code', [{
            type: 'text',
            text: '```ts\nconst answer: number = 42;\n```',
          }])}
          toolResults={new Map()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('const answer: number = 42;')).toBeInTheDocument();
    expect(container.querySelector('code.language-ts')).toBeInTheDocument();
    expect(container.querySelector('code.language-ts span.token')).not.toBeInTheDocument();
    expect(requestIdleCallback).toHaveBeenCalledWith(expect.any(Function), { timeout: 1500 });

    await act(async () => {
      idleCallback?.();
    });

    await waitFor(() => {
      expect(container.querySelector('code.language-ts span.token')).toBeInTheDocument();
      expect(screen.getByText('const')).toBeInTheDocument();
    });

    unmount();
  });
});

describe('read_file structured result view', () => {
  it('renders a ranged preview while preserving full returned output beside the live-file action', async () => {
    const onOpenFile = vi.fn();
    const lines = Array.from({ length: 25 }, (_, index) => `${index + 40}\tfixture line ${index + 40}`).join('\n');

    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-structured', [
            { type: 'tool_use', id: 'tool-read-structured', name: 'read_file', input: { path: 'src/lib.rs', offset: 40, limit: 25 } },
          ])}
          toolResults={new Map([['tool-read-structured', toolMessage('tool-read-structured', lines, 2, {
              type: 'read_file', path: 'src/lib.rs', requested_offset: 40, requested_limit: 25,
              returned_start_line: 40, returned_end_line: 64, returned_line_count: 25,
              total_line_count: 100, remaining_line_count: 36, viewer_available: true,
            })]])}
          onOpenFile={onOpenFile}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('src/lib.rs')).toBeInTheDocument();
    expect(screen.getByText(/25 lines • lines 40-64/)).toBeInTheDocument();
    expect(screen.getByText('requested 25')).toBeInTheDocument();
    expect(screen.getByText('fixture line 40')).toBeInTheDocument();
    expect(screen.queryByText('fixture line 60')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'View full file' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'View full file' }));
    expect(onOpenFile).toHaveBeenCalledWith('src/lib.rs', new Set(), 40, 64);

    fireEvent.click(screen.getByRole('button', { name: /Copy all returned lines/i }));
    await waitFor(() => expect(copyToClipboard).toHaveBeenCalledWith(lines, expect.any(AbortSignal)));

    expect(screen.getByText(/5 more returned lines/)).toBeInTheDocument();
    expect(screen.queryByText('fixture line 60')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Show all returned lines' }));
    expect(screen.getByText('fixture line 64')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Show preview' })).toHaveAttribute('aria-expanded', 'true');
  });

  it('keeps every returned line accessible when the full-file viewer is unavailable', async () => {
    const lines = Array.from({ length: 25 }, (_, index) => `${index + 1}\toutside line ${index + 1}`).join('\n');
    const copyMock = vi.mocked(copyToClipboard);
    copyMock.mockClear();

    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-unviewable', [
            { type: 'tool_use', id: 'tool-read-unviewable', name: 'read_file', input: { path: '/tmp/outside.txt' } },
          ])}
          toolResults={new Map([['tool-read-unviewable', toolMessage('tool-read-unviewable', lines, 2, {
            type: 'read_file', path: '/tmp/outside.txt', requested_offset: 1, requested_limit: 25,
            returned_start_line: 1, returned_end_line: 25, returned_line_count: 25,
            total_line_count: 25, remaining_line_count: 0, viewer_available: false,
          })]])}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );

    expect(screen.queryByText('outside line 25')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'View full file' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Show all returned lines' }));
    expect(screen.getByText('outside line 25')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Show preview' })).toHaveAttribute('aria-expanded', 'true');

    fireEvent.click(screen.getByRole('button', { name: /Copy all returned lines/i }));
    await waitFor(() => expect(copyMock).toHaveBeenCalledWith(lines, expect.any(AbortSignal)));
  });

  it('caps structured previews by characters without truncating copied historical output', async () => {
    const longLine = 'x'.repeat(20_000);
    const copyMock = vi.mocked(copyToClipboard);
    copyMock.mockClear();
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-long-line', [
            { type: 'tool_use', id: 'tool-read-long-line', name: 'read_file', input: { path: 'generated.min.js' } },
          ])}
          toolResults={new Map([['tool-read-long-line', toolMessage('tool-read-long-line', `     1\t${longLine}`, 2, {
            type: 'read_file', path: 'generated.min.js', requested_offset: 1, requested_limit: 2000,
            returned_start_line: 1, returned_end_line: 1, returned_line_count: 1,
            total_line_count: 1, remaining_line_count: 0, viewer_available: true,
          })]])}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText(/returned line truncated for preview/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /Copy all returned lines/i }));
    await waitFor(() => expect(copyMock).toHaveBeenCalledWith(`     1\t${longLine}`, expect.any(AbortSignal)));
  });

  it('preserves literal ellipses and distinguishes an empty range from an empty file', () => {
    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-empty-range', [
            { type: 'tool_use', id: 'tool-read-empty-range', name: 'read_file', input: { path: 'short.txt', offset: 99, limit: 5 } },
          ])}
          toolResults={new Map([['tool-read-empty-range', toolMessage('tool-read-empty-range', '', 2, {
            type: 'read_file', path: 'short.txt', requested_offset: 99, requested_limit: 5,
            returned_start_line: null, returned_end_line: null, returned_line_count: 0,
            total_line_count: 3, remaining_line_count: 0, viewer_available: true,
          })]])}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );

    expect(screen.queryByText('(empty file)')).not.toBeInTheDocument();
    expect(screen.getByText(/No lines returned for the requested range/)).toBeInTheDocument();
    expect(screen.getByText(/file contains 3 lines/)).toBeInTheDocument();

    render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-ellipsis', [
            { type: 'tool_use', id: 'tool-read-ellipsis', name: 'read_file', input: { path: 'ellipsis.txt' } },
          ])}
          toolResults={new Map([['tool-read-ellipsis', toolMessage('tool-read-ellipsis', '     1\tliteral…\n     2\tstill visible', 2, {
            type: 'read_file', path: 'ellipsis.txt', requested_offset: 1, requested_limit: 2000,
            returned_start_line: 1, returned_end_line: 2, returned_line_count: 2,
            total_line_count: 2, remaining_line_count: 0, viewer_available: true,
          })]])}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );
    expect(screen.getByText('still visible')).toBeInTheDocument();
    expect(screen.queryByText(/truncated for preview/)).not.toBeInTheDocument();
  });

  it('hides the viewer action for absolute and traversal read paths', () => {
    const metadata = {
      type: 'read_file', requested_offset: 1, requested_limit: 1,
      returned_start_line: 1, returned_end_line: 1, returned_line_count: 1,
      total_line_count: 1, remaining_line_count: 0, viewer_available: false,
    };
    const { rerender } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-absolute', [
            { type: 'tool_use', id: 'tool-read-absolute', name: 'read_file', input: { path: '/tmp/outside.txt' } },
          ])}
          toolResults={new Map([['tool-read-absolute', toolMessage('tool-read-absolute', '     1\toutside', 2, { ...metadata, path: '/tmp/outside.txt' })]])}
          onOpenFile={vi.fn()}
          filePathRootDir="/repo"
        />
      </MemoryRouter>,
    );
    expect(screen.queryByRole('button', { name: 'View full file' })).not.toBeInTheDocument();

    rerender(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-traversal', [
            { type: 'tool_use', id: 'tool-read-traversal', name: 'read_file', input: { path: '../outside.txt' } },
          ])}
          toolResults={new Map([['tool-read-traversal', toolMessage('tool-read-traversal', '     1\toutside', 2, { ...metadata, path: '../outside.txt' })]])}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );
    expect(screen.queryByRole('button', { name: 'View full file' })).not.toBeInTheDocument();

    rerender(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-in-root', [
            { type: 'tool_use', id: 'tool-read-in-root', name: 'read_file', input: { path: '/repo/src/in-root.txt' } },
          ])}
          toolResults={new Map([['tool-read-in-root', toolMessage('tool-read-in-root', '     1\tinside', 2, { ...metadata, path: '/repo/src/in-root.txt', viewer_available: true })]])}
          onOpenFile={vi.fn()}
          filePathRootDir="/repo"
        />
      </MemoryRouter>,
    );
    expect(screen.getByRole('button', { name: 'View full file' })).toBeInTheDocument();
  });

  it('renders empty and malformed fallback states', () => {
    const { rerender } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-empty', [
            { type: 'tool_use', id: 'tool-read-empty', name: 'read_file', input: { path: 'empty.txt' } },
          ])}
          toolResults={new Map([['tool-read-empty', toolMessage('tool-read-empty', '', 2, {
              type: 'read_file', path: 'empty.txt', requested_offset: 1, requested_limit: 2000,
              returned_start_line: null, returned_end_line: null, returned_line_count: 0,
              total_line_count: 0, remaining_line_count: 0, viewer_available: true,
            })]])}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText('(empty file)')).toBeInTheDocument();
    expect(screen.getByText('No file content returned')).toBeInTheDocument();

    rerender(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-read-malformed', [
            { type: 'tool_use', id: 'tool-read-malformed', name: 'read_file', input: { path: 'broken.txt', offset: 10, limit: 3 } },
          ])}
          toolResults={new Map([['tool-read-malformed', toolMessage('tool-read-malformed', 'oops\n12\tvalid line')]])}
          onOpenFile={vi.fn()}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText(/broken\.txt:10-12/)).toBeInTheDocument();
    expect(screen.queryByText(/Ignored .* non-numbered line/)).not.toBeInTheDocument();
    expect(screen.getByText(/oops/)).toBeInTheDocument();
  });
});

describe('compact tool summaries', () => {
  it('renders contextual compact cards and expands to full tool details', () => {
    mockDensity = 'compact';
    const message = agentMessage('agent-compact-tools', [
      { type: 'tool_use', id: 'tool-search', name: 'search', input: { pattern: 'compact|Tool|tool', path: 'ui/src', include: '*.tsx' } },
      { type: 'tool_use', id: 'tool-read', name: 'read_file', input: { path: 'ui/src/components/MessageComponents.tsx', offset: 711, limit: 40 } },
      { type: 'tool_use', id: 'tool-bash', name: 'bash', input: { op: 'run', cmd: './dev.py check' } },
    ]);
    const results = new Map<string, Message>([
      ['tool-search', toolMessage('tool-search', 'a.ts:1: one\nb.ts:2: two')],
      ['tool-read', toolMessage('tool-read', 'line one\nline two')],
      ['tool-bash', toolMessage('tool-bash', JSON.stringify({ status: 'exited', exit_code: 0, lines: [] }))],
    ]);

    const { container } = render(
      <MemoryRouter>
        <AgentMessage message={message} toolResults={results} onOpenFile={undefined} />
      </MemoryRouter>,
    );

    expect(container.querySelectorAll('.compact-tool-card')).toHaveLength(3);
    expect(screen.getByText('2 matches in 2 files')).toBeInTheDocument();
    expect(screen.getByText('2 lines')).toBeInTheDocument();
    expect(screen.getByText('exit 0')).toBeInTheDocument();
    expect(container.querySelectorAll('.tool-block')).toHaveLength(0);

    fireEvent.click(screen.getByRole('button', { name: /read_file: ui\/src\/components\/MessageComponents\.tsx:711-750 .*expand tool detail/i }));

    expect(container.querySelectorAll('.tool-block')).toHaveLength(3);
    expect(screen.getByText('ui/src/components/MessageComponents.tsx:711-750')).toBeInTheDocument();
  });

  it('expands compact tool details when find reveals a hidden result', async () => {
    mockDensity = 'compact';
    const message = agentMessage('agent-compact-find', [
      { type: 'tool_use', id: 'tool-read', name: 'read_file', input: { path: 'src/hidden.ts', offset: 1, limit: 1 } },
    ]);
    const results = new Map<string, Message>([
      ['tool-read', toolMessage('tool-read', '     1\thidden token')],
    ]);
    const fragmentId = buildReadFileOutputProjection('     1\thidden token', { path: 'src/hidden.ts' }, { toolUseId: 'tool-read' }).fragments[1]!.fragmentId;
    const revealRequest = {
      nonce: 1,
      unitKey: 'unit-1',
      fragmentId,
      revealTarget: {
        kind: 'tool-result-read-file' as const,
        toolUseId: 'tool-read',
        fragmentId,
        lineNumber: 1,
        path: 'src/hidden.ts',
      },
    };

    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={message}
          toolResults={results}
          onOpenFile={undefined}
          unitKey="unit-1"
          revealRequest={revealRequest}
          activeHighlight={{ fragmentId: revealRequest.fragmentId, start: 2, end: 8, owner: 'tool-result', toolUseId: 'tool-read' }}
        />
      </MemoryRouter>,
    );

    await waitFor(() => expect(container.querySelectorAll('.tool-block')).toHaveLength(1));
    expect(container.querySelector('.viewer-find-inline-match--active')?.textContent).toBe('hidden');
  });

  it('scopes identical fragment IDs to the owning tool use', async () => {
    mockDensity = 'full';
    const message = agentMessage('agent-owner-scope', [
      { type: 'tool_use', id: 'read-a', name: 'read_file', input: { path: 'a.ts', offset: 1, limit: 1 } },
      { type: 'tool_use', id: 'read-b', name: 'read_file', input: { path: 'b.ts', offset: 1, limit: 1 } },
    ]);
    const results = new Map<string, Message>([
      ['read-a', toolMessage('read-a', '     1\tsame token')],
      ['read-b', toolMessage('read-b', '     1\tsame token')],
    ]);
    const fragmentId = buildReadFileOutputProjection('     1\tsame token', { path: 'b.ts' }, { toolUseId: 'read-b' }).fragments[1]!.fragmentId;

    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={message}
          toolResults={results}
          onOpenFile={undefined}
          unitKey="unit-owner-scope"
          activeHighlight={{ fragmentId, start: 2, end: 6, owner: 'tool-result', toolUseId: 'read-b' }}
        />
      </MemoryRouter>,
    );

    expect(container.querySelector('[data-tool-id="read-a"] .viewer-find-inline-match--active')).toBeNull();
    expect(container.querySelector('[data-tool-id="read-b"] .viewer-find-inline-match--active')?.textContent).toBe('same');
  });

  it('does not parse the read_file truncation notice as a source line', () => {
    mockDensity = 'full';
    const longLine = `     1\t${'x'.repeat(5100)}`;
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-long-read', [
            { type: 'tool_use', id: 'long-read', name: 'read_file', input: { path: 'long.ts', offset: 1, limit: 1 } },
          ])}
          toolResults={new Map([['long-read', toolMessage('long-read', longLine)]])}
          onOpenFile={undefined}
        />
      </MemoryRouter>,
    );
    expect(container.querySelectorAll('.tool-output-truncation')).toHaveLength(1);
    expect(container.querySelectorAll('[data-fragment-id^="read-file-line:"]')).toHaveLength(1);
    expect(container.querySelector('[data-fragment-id^="read-file-line:"]')?.textContent).not.toContain('more chars');
  });

  it('keeps long read_file content capped for an active path match', () => {
    mockDensity = 'full';
    const longLine = `     1\t${'x'.repeat(5100)}`;
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-path-cap', [
            { type: 'tool_use', id: 'path-cap', name: 'read_file', input: { path: 'long.ts', offset: 1, limit: 1 } },
          ])}
          toolResults={new Map([['path-cap', toolMessage('path-cap', longLine)]])}
          onOpenFile={undefined}
          activeHighlight={{ owner: 'tool-result', toolUseId: 'path-cap', fragmentId: 'read-file-path', start: 0, end: 7 }}
        />
      </MemoryRouter>,
    );
    expect(container.querySelector('.viewer-find-inline-match--active')?.textContent).toBe('long.ts');
    expect(container.querySelector('.read-file-results')?.textContent?.length).toBeLessThan(5100);
  });
});

describe('console log find parity', () => {
  it('uses opaque highlighting for failed console-log results', () => {
    const errorText = 'console log capture failed';
    const { container } = render(
      <MemoryRouter>
        <AgentMessage
          message={agentMessage('agent-console-error', [
            { type: 'tool_use', id: 'console-error', name: 'browser_recent_console_logs', input: {} },
          ])}
          toolResults={new Map([['console-error', {
            ...toolMessage('console-error', errorText),
            content: { tool_use_id: 'console-error', error: errorText, is_error: true },
          }]])}
          onOpenFile={undefined}
          activeHighlight={{
            owner: 'tool-result',
            toolUseId: 'console-error',
            fragmentId: 'terminal-result:opaque',
            start: 0,
            end: 'console'.length,
          }}
        />
      </MemoryRouter>,
    );
    expect(container.querySelector('.viewer-find-inline-match--active')?.textContent).toBe('console');
  });
});

describe('SubAgentStatus inline activity', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    FakeEventSource.instances = [];
    vi.stubGlobal('EventSource', FakeEventSource);
    (api.getConversationSlug as ReturnType<typeof vi.fn>).mockResolvedValue('agent-1-slug');
  });

  it.each([false, true])('keeps exact delegated task and actual child metadata lazy for a completed=%s card', async (completed) => {
    const task = `  Inspect every file\n\n<script>alert("task")</script>\n\t${'longtask'.repeat(220)}\nKeep trailing whitespace  `;
    const child = { ...baseConversation, id: 'agent-task', model: 'unknown/custom-child-route', ...(completed ? {} : { effort: null }) };
    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: completed ? [] : [{ agent_id: 'agent-task', task }],
      completed_results: completed ? [{ agent_id: 'agent-task', task, outcome: { type: 'success', result: 'Child outcome' } }] : [],
    };
    let resolveSnapshot!: (value: unknown) => void;
    (api.getConversation as ReturnType<typeof vi.fn>).mockReturnValueOnce(new Promise((resolve) => { resolveSnapshot = resolve; }));
    const { container } = render(<MemoryRouter><SubAgentStatus stateData={state} /></MemoryRouter>);
    expect(api.getConversation).not.toHaveBeenCalled();
    expect(container.querySelector('.subagent-task-details')).toBeNull();
    expect(container.querySelector('.subagent-label')?.textContent).toBe(task.slice(0, 71) + '…');
    const expand = container.querySelector('.subagent-expand-button')!;
    fireEvent.click(expand);
    expect(screen.getByText('Model: Loading…')).toBeInTheDocument();
    expect(screen.queryByText(`Model: ${baseConversation.model}`)).not.toBeInTheDocument();
    expect(container.querySelectorAll('.subagent-task-details')).toHaveLength(1);
    const details = container.querySelector('details')!;
    expect(details).not.toHaveAttribute('open');
    fireEvent.click(screen.getByText('Delegated task'));
    expect(details).toHaveAttribute('open');
    expect(container.querySelector('.subagent-delegated-task-text')?.textContent).toBe(task);
    expect(container.querySelector('script')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Copy delegated task' }));
    await waitFor(() => expect(copyToClipboard).toHaveBeenCalledExactlyOnceWith(task, expect.any(AbortSignal)));
    expect(expand).toHaveAttribute('aria-expanded', 'true');
    expect(api.getConversation).toHaveBeenCalledExactlyOnceWith('agent-task');
    await act(async () => resolveSnapshot({ conversation: child, messages: [], agent_working: !completed, presentation_mode: completed ? 'idle' : 'working', context_window_size: 0 }));
    expect(await screen.findByText('Model: unknown/custom-child-route')).toBeInTheDocument();
    expect(screen.getByText(`Effort: ${completed ? 'not reported' : 'model default'}`)).toBeInTheDocument();
    expect(screen.queryByText(`Model: ${baseConversation.model}`)).not.toBeInTheDocument();
    expect(container.querySelectorAll('.subagent-task-details')).toHaveLength(1);
    expect(details).toHaveAttribute('open');
    fireEvent.click(expand);
    expect(container.querySelector('.subagent-task-details')).toBeNull();
    expect(api.getConversation).toHaveBeenCalledTimes(1);
  });

  it('keeps the delegated task inspectable when child loading fails without substituting a parent model', async () => {
    const task = 'Task still available\n  even if the child cannot be loaded';
    (api.getConversation as ReturnType<typeof vi.fn>).mockRejectedValueOnce(new Error('Child snapshot unavailable'));
    const state: ConversationState = {
      type: 'awaiting_sub_agents', pending: [{ agent_id: 'agent-error', task }], completed_results: [],
    };
    const { container } = render(<MemoryRouter><SubAgentStatus stateData={state} /></MemoryRouter>);
    fireEvent.click(container.querySelector('.subagent-expand-button')!);
    expect(await screen.findByText('Model: Unavailable')).toBeInTheDocument();
    expect(screen.getByText('Effort: not reported')).toBeInTheDocument();
    expect(screen.queryByText(`Model: ${baseConversation.model}`)).not.toBeInTheDocument();
    expect(screen.getByText('Child snapshot unavailable')).toBeInTheDocument();
    fireEvent.click(screen.getByText('Delegated task'));
    expect(container.querySelector('.subagent-delegated-task-text')?.textContent).toBe(task);
  });

  it('shows compact status plus lazy-loaded child tool timeline', async () => {
    const childMessages = [
      agentMessage('agent-msg-1', [
        { type: 'text', text: 'I will inspect the target directory first.' },
        { type: 'tool_use', id: 'tool-1', name: 'bash', input: { cmd: 'ls /root/var' } },
      ]),
      toolMessage('tool-1', 'cache\nlog\ntmp'),
    ];

    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [],
      completed_results: [{
        agent_id: 'agent-1',
        task: 'Review telescope config',
        outcome: { type: 'success', result: 'Found the config issue.' },
      }],
    };

    render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    expect(screen.getByText('success')).toBeInTheDocument();
    expect(screen.getByText('activity')).toBeInTheDocument();
    expect(api.getConversation).not.toHaveBeenCalled();

    (api.getConversation as ReturnType<typeof vi.fn>).mockResolvedValueOnce({
      conversation: baseConversation,
      messages: childMessages,
      agent_working: false,
      presentation_mode: 'idle',
      context_window_size: 0,
    });
    fireEvent.click(screen.getByText(/Review telescope config/));
    await waitFor(() => expect(api.getConversation).toHaveBeenCalledTimes(1));

    expect(await screen.findByText(/I will inspect/)).toBeInTheDocument();
    expect(screen.getByText('bash')).toBeInTheDocument();
    expect(screen.getByText('ls /root/var')).toBeInTheDocument();
    expect(screen.getByText('cache')).toBeInTheDocument();
    expect(screen.getByText('final outcome')).toBeInTheDocument();
    expect(screen.getByText(/Found the config issue/)).toBeInTheDocument();
  });

  it('resolves sub-agent transcript and final-result Markdown images against the child root', async () => {
    const childConversation = {
      ...baseConversation,
      cwd: '/repo/child-worktree',
      worktree_path: '/repo/child-worktree',
    };
    const childMessages = [
      agentMessage('agent-msg-image', [{
        type: 'text',
        text: 'Child transcript image: ![child-shot](ui/qa-artifacts/child.png)',
      }]),
    ];

    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [],
      completed_results: [{
        agent_id: 'agent-1',
        task: 'Capture screenshot evidence',
        outcome: { type: 'success', result: 'Final image: ![final-shot](ui/qa-artifacts/final.png)' },
      }],
    };

    render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    (api.getConversation as ReturnType<typeof vi.fn>).mockResolvedValueOnce({
      conversation: childConversation,
      messages: childMessages,
      agent_working: false,
      presentation_mode: 'idle',
      context_window_size: 0,
    });
    fireEvent.click(screen.getByText(/Capture screenshot evidence/));
    await waitFor(() => expect(api.getConversation).toHaveBeenCalledTimes(1));

    expect(await screen.findByRole('img', { name: 'child-shot' })).toHaveAttribute(
      'src',
      '/preview/repo/child-worktree/ui/qa-artifacts/child.png',
    );
    expect(screen.getByRole('img', { name: 'final-shot' })).toHaveAttribute(
      'src',
      '/preview/repo/child-worktree/ui/qa-artifacts/final.png',
    );
  });

  it('resolves streaming sub-agent Markdown images against the child root', async () => {
    const childConversation = {
      ...baseConversation,
      cwd: '/repo/streaming-child',
      worktree_path: '/repo/streaming-child',
      state: { type: 'llm_requesting' as const, attempt: 1 },
    };
    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [{ agent_id: 'agent-1', task: 'Stream screenshot evidence' }],
      completed_results: [],
    };

    (api.getConversation as ReturnType<typeof vi.fn>).mockResolvedValueOnce({
      conversation: childConversation,
      messages: [],
      agent_working: true,
      presentation_mode: 'working',
      context_window_size: 0,
    });

    render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByText(/Stream screenshot evidence/));
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
    act(() => {
      emitInit(FakeEventSource.instances[0]!, [], [], childConversation);
      FakeEventSource.instances[0]!.emit('message', { opening: null,
        sequence_id: 101,
        message: {
          event_presentation: null,
          message_id: 'child-live-message',
          origin: { kind: 'unknown_historical' },
          conversation_id: childConversation.id,
          sequence_id: 101,
          message_type: 'agent',
          content: [{ type: 'text', text: '![live-shot](ui/qa-artifacts/live.png)' }],
          created_at: '2024-01-01T00:00:01Z',
        },
      });
    });

    await waitFor(() => {
      expect(screen.getByRole('img', { name: 'live-shot' })).toHaveAttribute(
        'src',
        '/preview/repo/streaming-child/ui/qa-artifacts/live.png',
      );
    });
  });

  it('folds child stream init pending events before advancing sequence floor', async () => {
    const initialMessage = agentMessage('agent-msg-1', [
      { type: 'tool_use', id: 'tool-1', name: 'bash', input: { cmd: 'ls /root/var' } },
    ], 2);
    const pendingTool = toolMessage('tool-1', 'cache\nlog\ntmp', 3);

    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [{ agent_id: 'agent-1', task: 'Review telescope config' }],
      completed_results: [],
    };

    (api.getConversation as ReturnType<typeof vi.fn>).mockResolvedValueOnce({
      conversation: baseConversation,
      messages: [initialMessage],
      agent_working: true,
      presentation_mode: 'working',
      context_window_size: 0,
    });

    render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByText(/Review telescope config/));
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
    act(() => emitInit(FakeEventSource.instances[0]!, [{ ...initialMessage, origin: { kind: 'unknown_historical' } }], [{ opening: null,
      type: 'message',
      sequence_id: pendingTool.sequence_id,
      message: { ...pendingTool, origin: { kind: 'unknown_historical' } },
    }], baseConversation, { anchor: 2, tip: 3 }));

    expect(await screen.findByText('bash')).toBeInTheDocument();
    expect(screen.getByText('cache')).toBeInTheDocument();
  });

  it('surfaces typed backend errors from child streams', async () => {
    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [{ agent_id: 'agent-1', task: 'Review telescope config' }],
      completed_results: [],
    };

    (api.getConversation as ReturnType<typeof vi.fn>).mockResolvedValueOnce({
      conversation: baseConversation,
      messages: [],
      agent_working: true,
      presentation_mode: 'working',
      context_window_size: 0,
    });

    render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByText(/Review telescope config/));
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
    act(() => FakeEventSource.instances[0]!.emit('error', { opening: null,
      type: 'error',
      sequence_id: 2,
      message: 'Child auth expired',
      error: { kind: 'credential' },
    }));

    expect(await screen.findByText('Child auth expired')).toBeInTheDocument();
  });

  it('retries live expansion until the child conversation row exists', async () => {
    vi.useFakeTimers();
    (api.getConversation as ReturnType<typeof vi.fn>)
      .mockRejectedValueOnce(new Error('Conversation not found'))
      .mockResolvedValueOnce({
        conversation: baseConversation,
        messages: [],
        agent_working: true,
        presentation_mode: 'working',
        context_window_size: 0,
      });

    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [{ agent_id: 'agent-1', task: 'Review telescope config' }],
      completed_results: [],
    };

    render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    try {
      fireEvent.click(screen.getByText(/Review telescope config/));
      await act(async () => { await Promise.resolve(); });
      expect(api.getConversation).toHaveBeenCalledTimes(1);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(500);
      });
      expect(FakeEventSource.instances).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('streams each expanded running sub-agent concurrently (no global single-stream cap)', async () => {
    (api.getConversation as ReturnType<typeof vi.fn>)
      .mockResolvedValueOnce({
        conversation: baseConversation,
        messages: [],
        agent_working: true,
        presentation_mode: 'working',
        context_window_size: 0,
      })
      .mockResolvedValueOnce({
        conversation: { ...baseConversation, id: 'agent-2', slug: 'agent-2-slug' },
        messages: [],
        agent_working: true,
        presentation_mode: 'working',
        context_window_size: 0,
      });

    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [
        { agent_id: 'agent-1', task: 'First running task' },
        { agent_id: 'agent-2', task: 'Second running task' },
      ],
      completed_results: [],
    };

    render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByText(/First running task/));
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
    fireEvent.click(screen.getByText(/Second running task/));

    // The global single-live-stream cap was removed (HTTP/2 multiplexes), so
    // both expanded running sub-agents stream concurrently with no error.
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(2));
    expect(screen.queryByText(/Another live sub-agent stream/)).not.toBeInTheDocument();
  });

  it('preserves expanded state when a pending sub-agent completes', async () => {
    (api.getConversation as ReturnType<typeof vi.fn>).mockResolvedValueOnce({
      conversation: baseConversation,
      messages: [],
      agent_working: true,
      presentation_mode: 'working',
      context_window_size: 0,
    }).mockResolvedValueOnce({
      conversation: baseConversation,
      messages: [],
      agent_working: false,
      presentation_mode: 'idle',
      context_window_size: 0,
    });

    const pendingState: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [{ agent_id: 'agent-1', task: 'Review telescope config' }],
      completed_results: [],
    };
    const completedState: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [],
      completed_results: [{
        agent_id: 'agent-1',
        task: 'Review telescope config',
        outcome: { type: 'success', result: 'Done without collapsing.' },
      }],
    };

    const { rerender } = render(
      <MemoryRouter>
        <SubAgentStatus stateData={pendingState} />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByText(/Review telescope config/));
    await waitFor(() => expect(screen.getByRole('button', { expanded: true })).toBeInTheDocument());
    fireEvent.click(screen.getByText('Delegated task'));
    const taskDetails = screen.getByText('Delegated task').closest('details');
    expect(taskDetails).toHaveAttribute('open');

    rerender(
      <MemoryRouter>
        <SubAgentStatus stateData={completedState} />
      </MemoryRouter>,
    );

    expect(screen.getByRole('button', { expanded: true })).toBeInTheDocument();
    expect(await screen.findByText('final outcome')).toBeInTheDocument();
    expect(screen.getByText(/Done without collapsing/)).toBeInTheDocument();
    expect(screen.getAllByText('Delegated task')).toHaveLength(1);
    expect(screen.getByText('Delegated task').closest('details')).toBe(taskDetails);
    expect(taskDetails).toHaveAttribute('open');
  });

  it('renders implicit completion as successful with its exact result', () => {
    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [],
      completed_results: [{
        agent_id: 'agent-1',
        task: 'Finish during grace turn',
        outcome: { type: 'implicit_completion', result: 'Exact grace-turn result.' },
      }],
    };

    const { container } = render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    expect(screen.getByText('completed')).toBeInTheDocument();
    expect(screen.getByText('Exact grace-turn result.')).toBeInTheDocument();
    expect(container.querySelector('.subagent-item.implicit-completion .subagent-icon svg')).not.toBeNull();
  });

  it('renders timeout as a distinct state', async () => {
    const state: ConversationState = {
      type: 'awaiting_sub_agents',
      pending: [],
      completed_results: [{
        agent_id: 'agent-1',
        task: 'Slow task',
        outcome: { type: 'timed_out' },
      }],
    };

    render(
      <MemoryRouter>
        <SubAgentStatus stateData={state} />
      </MemoryRouter>,
    );

    expect(screen.getByText('timed out')).toBeInTheDocument();
    expect(screen.getByText(/exceeded its time limit/)).toBeInTheDocument();
  });
});

describe('sub-agent persistent summary', () => {
  it('counts success and implicit completion together in a mixed summary', () => {
    const block: ContentBlock = { type: 'tool_use', id: 'spawn-mixed', name: 'spawn_agents', input: { tasks: [] } };
    const result = toolMessage('spawn-mixed', 'Sub-agent results', 2, {
      type: 'subagent_summary',
      results: [
        { agent_id: 'success', task: 'Success task', outcome: { type: 'success', result: 'Success result' } },
        { agent_id: 'implicit', task: 'Grace task', outcome: { type: 'implicit_completion', result: 'Grace result' } },
        { agent_id: 'failed', task: 'Failure task', outcome: { type: 'failure', error: 'Failure result' } },
        { agent_id: 'timeout', task: 'Timeout task', outcome: { type: 'timed_out' } },
      ],
    });

    const { container } = render(
      <MemoryRouter>
        <ToolUseBlock block={block} result={result} onOpenFile={undefined} />
      </MemoryRouter>,
    );

    expect(container.querySelector('.subagent-summary-stats .success')).toHaveTextContent('2');
    expect(container.querySelectorAll('.subagent-summary-stats .error')).toHaveLength(2);
    expect(screen.getByText('Grace result')).toBeInTheDocument();
    expect(within(container.querySelector('.subagent-item.implicit-completion') as HTMLElement).getByText('completed')).toBeInTheDocument();
    expect(container.querySelector('.subagent-item.implicit-completion .subagent-icon svg')).not.toBeNull();
  });
});

describe('historical fork proposal results and review behavior', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  function forkToolResult(proposalId: string): Message {
    return {
      event_presentation: null,
      message_id: 'tool-fork',
      sequence_id: 2,
      conversation_id: 'agent-1',
      message_type: 'tool',
      content: {
        tool_use_id: 'tool-fork',
        content: 'Fork proposal recorded; pending review.',
        is_error: false,
      },
      // The proposal id rides the tool-result display_data (REQ-PROJ-034).
      display_data: { fork_proposal_id: proposalId },
      created_at: '2026-01-01T00:00:01Z',
    };
  }

  function proposal(overrides: Partial<ForkProposalSummary>): ForkProposalSummary {
    return {
      id: 'prop-1',
      status: 'pending',
      title: 'Fix the parser bug',
      priority: 'p2',
      task_file: 'tasks/00042-p2-ready--fix-parser.md',
      body: '# Fix the parser bug\n\nThe tokenizer drops trailing commas.',
      ...overrides,
    };
  }

  function renderTranscript(proposals: ForkProposalSummary[]) {
    (api.listForkProposals as ReturnType<typeof vi.fn>).mockResolvedValue(proposals);
    const message = agentMessage('agent-msg-fork', [
      { type: 'tool_use', id: 'tool-fork', name: 'propose_task', input: { task_file: 'tasks/00042-p2-ready--fix-parser.md' } },
    ]);
    return render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1">
          <AgentMessage
            message={message}
            toolResults={new Map([['tool-fork', forkToolResult('prop-1')]])}
            onOpenFile={undefined}
          />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );
  }

  it('keeps legacy pending fork result text without offering Review', async () => {
    renderTranscript([proposal({ status: 'pending' })]);
    expect(await screen.findByText('Task fork proposed')).toBeInTheDocument();
    expect(screen.getByText('Fork proposal recorded; pending review.')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Review' })).not.toBeInTheDocument();
  });

  it('keeps the resolved fork navigation', async () => {
    renderTranscript([
      proposal({ status: 'spawned', fork_conversation_id: 'fork-conv-9' }),
    ]);
    expect(await screen.findByRole('button', { name: 'Forked' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Review' })).not.toBeInTheDocument();
  });

  it('shows a dismissed terminal status with no Review action', async () => {
    renderTranscript([proposal({ status: 'dismissed' })]);
    expect(await screen.findByText('Dismissed')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Review' })).not.toBeInTheDocument();
  });

  it('renders fenced mermaid diagrams in proposal bodies', async () => {
    const { container } = render(
      <ForkProposalReview
        proposal={proposal({
          status: 'pending',
          body: ['# Fix the parser bug', '', '```mermaid', 'flowchart TD', '  A --> B', '```'].join('\n'),
        })}
        onApprove={vi.fn()}
        onDismiss={vi.fn()}
        onRequestChanges={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    expect(await screen.findByTestId('mermaid-diagram')).toBeInTheDocument();
    expect(container.querySelector('code.language-mermaid')).not.toBeInTheDocument();
  });

  // Bug 1: a non-conflict action failure must leave the modal interactive so the
  // user can retry or Escape out, rather than stranding it permanently busy.
  // The provider catches the failure and resolves its action promise WITHOUT
  // closing the modal (no onOutcome → ForkReviewOverlay stays mounted); the
  // modal must still clear `busy`.
  it('re-enables the review modal after a failed action settles (so Escape/retry work)', async () => {
    // Models the provider's caught-error path: promise resolves, modal not unmounted.
    const onApprove = vi.fn().mockResolvedValue(undefined);
    const onClose = vi.fn();
    render(
      <ForkProposalReview
        proposal={proposal({ status: 'pending' })}
        onApprove={onApprove}
        onDismiss={vi.fn()}
        onRequestChanges={vi.fn()}
        onClose={onClose}
      />,
    );

    const approveBtn = screen.getByRole('button', { name: /Approve/ });
    await act(async () => {
      fireEvent.click(approveBtn);
    });

    // The action rejected; the modal must not be stuck disabled.
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Dismiss' })).not.toBeDisabled();
      expect(screen.getByRole('button', { name: /Approve/ })).not.toBeDisabled();
    });

    // Escape is honored again now that busy is cleared.
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onClose).toHaveBeenCalled();
  });

  // Bug 2: a proposal id that arrives after the initial list fetch (live
  // conversation) must trigger a refetch so its status appears.
  it('refetches for an id missing from the initial list, then renders its status', async () => {
    const listMock = api.listForkProposals as ReturnType<typeof vi.fn>;
    // First fetch returns no proposals; the streamed id isn't known yet.
    listMock.mockResolvedValueOnce([]);
    // The triggered refetch now learns about the proposal.
    listMock.mockResolvedValueOnce([proposal({ status: 'pending' })]);

    const message = agentMessage('agent-msg-fork', [
      { type: 'tool_use', id: 'tool-fork', name: 'propose_task', input: { task_file: 'tasks/00042-p2-ready--fix-parser.md' } },
    ]);
    render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1">
          <AgentMessage
            message={message}
            toolResults={new Map([['tool-fork', forkToolResult('prop-1')]])}
            onOpenFile={undefined}
          />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );

    expect(await screen.findByText('Task fork proposed')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Review' })).not.toBeInTheDocument();
    expect(listMock).toHaveBeenCalledTimes(2);
  });

  it('drops a fork approval outcome when route ownership changes while the action is pending', async () => {
    let resolveApproval!: (value: { fork_conversation_id: string }) => void;
    (api.approveForkProposal as ReturnType<typeof vi.fn>).mockReturnValue(
      new Promise((resolve) => { resolveApproval = resolve; }),
    );
    (api.listForkProposals as ReturnType<typeof vi.fn>).mockResolvedValue([
      proposal({ status: 'pending' }),
    ]);
    const onOutcome = vi.fn();
    const onError = vi.fn();

    function ApproveHarness() {
      const fork = useForkProposals();
      return fork
        ? <button type="button" onClick={() => void fork.approve('prop-1')}>trigger-approve</button>
        : null;
    }

    const { rerender } = render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1" onOutcome={onOutcome} onError={onError}>
          <ApproveHarness />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );
    fireEvent.click(screen.getByText('trigger-approve'));
    rerender(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={2} conversationId="agent-2" onOutcome={onOutcome} onError={onError}>
          <ApproveHarness />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );

    resolveApproval({ fork_conversation_id: 'stale-fork' });
    await act(async () => Promise.resolve());

    expect(onOutcome).not.toHaveBeenCalled();
    expect(onError).not.toHaveBeenCalled();
  });

  it('carries the initiating route owner through a fork approval outcome', async () => {
    (api.approveForkProposal as ReturnType<typeof vi.fn>).mockResolvedValue({
      fork_conversation_id: 'fork-conv-9',
    });
    (api.listForkProposals as ReturnType<typeof vi.fn>).mockResolvedValue([
      proposal({ status: 'pending' }),
    ]);
    const onOutcome = vi.fn();

    function ApproveHarness() {
      const fork = useForkProposals();
      return fork
        ? <button type="button" onClick={() => void fork.approve('prop-1')}>trigger-approve-owned</button>
        : null;
    }

    render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={7} conversationId="agent-1" onOutcome={onOutcome}>
          <ApproveHarness />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );
    fireEvent.click(screen.getByText('trigger-approve-owned'));

    await waitFor(() => expect(onOutcome).toHaveBeenCalledWith({
      kind: 'spawned',
      conversationId: 'fork-conv-9',
      ownerGeneration: 7,
    }));
  });

  // Bug 3: a dismiss that returns no_op (resolved in another tab) must NOT show a
  // local "dismissed" terminal state; it refetches and surfaces already_resolved.
  it('honors a no_op dismiss: no local dismissed state, refetches true status', async () => {
    const onOutcome = vi.fn();
    (api.dismissForkProposal as ReturnType<typeof vi.fn>).mockResolvedValue({
      success: true,
      no_op: true,
    });
    const listMock = api.listForkProposals as ReturnType<typeof vi.fn>;
    // Initial list: pending. Post-dismiss refetch: the real resolution (spawned).
    listMock.mockResolvedValueOnce([proposal({ status: 'pending' })]);
    listMock.mockResolvedValueOnce([
      proposal({ status: 'spawned', fork_conversation_id: 'fork-conv-9' }),
    ]);

    function DismissHarness() {
      const fork = useForkProposals();
      if (!fork) return null;
      return (
        <button type="button" onClick={() => void fork.dismiss('prop-1')}>
          trigger-dismiss
        </button>
      );
    }

    render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1" onOutcome={onOutcome}>
          <DismissHarness />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );

    // Wait for the initial list fetch to settle.
    await waitFor(() => expect(listMock).toHaveBeenCalledTimes(1));

    await act(async () => {
      fireEvent.click(screen.getByText('trigger-dismiss'));
    });

    await waitFor(() => {
      expect(onOutcome).toHaveBeenCalledWith({ kind: 'already_resolved', ownerGeneration: 1 });
    });
    // A no_op dismiss never reports a 'dismissed' outcome...
    expect(onOutcome).not.toHaveBeenCalledWith({ kind: 'dismissed' });
    // ...and it refetches to reconcile the true status.
    await waitFor(() => expect(listMock).toHaveBeenCalledTimes(2));
  });

  // Bug N4: when the origin conversation reaches a terminal state the backend
  // retires its pending proposals to `dismissed`. The provider must refetch once
  // on that transition so the displayed status updates without a reload.
  it('refetches and renders the dismissed status when the origin goes terminal', async () => {
    const listMock = api.listForkProposals as ReturnType<typeof vi.fn>;
    // Initial list: pending. Post-terminal refetch: retired.
    listMock.mockResolvedValueOnce([proposal({ status: 'pending' })]);
    listMock.mockResolvedValueOnce([proposal({ status: 'dismissed' })]);

    const message = agentMessage('agent-msg-fork', [
      { type: 'tool_use', id: 'tool-fork', name: 'propose_task', input: { task_file: 'tasks/00042-p2-ready--fix-parser.md' } },
    ]);

    function Harness({ terminal }: { terminal: boolean }) {
      return (
        <MemoryRouter>
          <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1" originTerminal={terminal}>
            <AgentMessage
              message={message}
              toolResults={new Map([['tool-fork', forkToolResult('prop-1')]])}
              onOpenFile={undefined}
            />
          </ForkProposalsProvider>
        </MemoryRouter>
      );
    }

    const { rerender } = render(<Harness terminal={false} />);

    expect(await screen.findByText('Task fork proposed')).toBeInTheDocument();
    expect(listMock).toHaveBeenCalledTimes(1);

    // Origin transitions to terminal → the false→true edge triggers a refetch.
    await act(async () => {
      rerender(<Harness terminal={true} />);
    });

    await waitFor(() => expect(listMock).toHaveBeenCalledTimes(2));
    expect(await screen.findByText('Dismissed')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Review' })).not.toBeInTheDocument();
  });

  // Bug P2 (race-proof withdrawal): the terminal `state_change` can arrive before
  // the backend retires the pending proposals, so the immediate refetch may still
  // read a `pending` row. The affordance must NOT offer Review when the origin is
  // terminal — it withdraws to a "No longer available" state regardless of the
  // stored status, because approve/request-changes would 409.
  it('withdraws Review for a pending proposal whose origin is terminal (store still reports pending)', async () => {
    const listMock = api.listForkProposals as ReturnType<typeof vi.fn>;
    // The backend hasn't retired yet: every fetch (initial + terminal refetch +
    // retry) reads the still-pending row. The UI must withdraw regardless.
    listMock.mockResolvedValue([proposal({ status: 'pending' })]);

    const message = agentMessage('agent-msg-fork', [
      { type: 'tool_use', id: 'tool-fork', name: 'propose_task', input: { task_file: 'tasks/00042-p2-ready--fix-parser.md' } },
    ]);

    render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1" originTerminal={true}>
          <AgentMessage
            message={message}
            toolResults={new Map([['tool-fork', forkToolResult('prop-1')]])}
            onOpenFile={undefined}
          />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );

    // Withdrawn state shows; no Review action despite the store reporting pending.
    expect(await screen.findByText('No longer available')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Review' })).not.toBeInTheDocument();
  });

  // Bug P2 (resolved proposals survive): a proposal already resolved
  // (spawned/promoted) before the origin went terminal keeps its real terminal
  // status + link — withdrawal applies only to still-`pending` proposals.
  it('keeps a spawned terminal status (and link) when the origin is terminal', async () => {
    (api.listForkProposals as ReturnType<typeof vi.fn>).mockResolvedValue([
      proposal({ status: 'spawned', fork_conversation_id: 'fork-conv-9' }),
    ]);

    const message = agentMessage('agent-msg-fork', [
      { type: 'tool_use', id: 'tool-fork', name: 'propose_task', input: { task_file: 'tasks/00042-p2-ready--fix-parser.md' } },
    ]);

    render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1" originTerminal={true}>
          <AgentMessage
            message={message}
            toolResults={new Map([['tool-fork', forkToolResult('prop-1')]])}
            onOpenFile={undefined}
          />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );

    // The Forked link survives a terminal origin; it is not withdrawn.
    expect(await screen.findByRole('button', { name: 'Forked' })).toBeInTheDocument();
    expect(screen.queryByText('No longer available')).not.toBeInTheDocument();
  });

  // Bug N5: a 409 from approve is ambiguous. If the post-conflict refetch shows
  // the proposal STILL pending, the conflict was an actionable precondition
  // failure (e.g. a branch collision) — surface its message, do NOT claim the
  // proposal was already resolved.
  it('surfaces the conflict message when an approve 409 leaves the proposal pending', async () => {
    const onOutcome = vi.fn();
    const onError = vi.fn();
    (api.approveForkProposal as ReturnType<typeof vi.fn>).mockRejectedValue(
      new ConflictError({
        error: 'Branch tasks/00042 already exists outside this fork',
        error_type: 'branch_collision',
      }),
    );
    const listMock = api.listForkProposals as ReturnType<typeof vi.fn>;
    // Initial + post-conflict refetch both show the proposal still pending.
    listMock.mockResolvedValue([proposal({ status: 'pending' })]);

    function ApproveHarness() {
      const fork = useForkProposals();
      if (!fork) return null;
      return (
        <button type="button" onClick={() => void fork.approve('prop-1')}>
          trigger-approve
        </button>
      );
    }

    render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1" onOutcome={onOutcome} onError={onError}>
          <ApproveHarness />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );

    await waitFor(() => expect(listMock).toHaveBeenCalledTimes(1));
    await act(async () => {
      fireEvent.click(screen.getByText('trigger-approve'));
    });

    // The actionable conflict surfaces its message...
    await waitFor(() => {
      expect(onError).toHaveBeenCalledWith('Branch tasks/00042 already exists outside this fork');
    });
    // ...and the proposal is NOT falsely reported as already resolved.
    expect(onOutcome).not.toHaveBeenCalledWith({ kind: 'already_resolved' });
  });

  // Bug N5 (other branch): a 409 whose refetch shows a TERMINAL status is a
  // genuine resolution in another tab — keep the "already resolved" behavior.
  it('reports already_resolved when an approve 409 refetch shows a terminal status', async () => {
    const onOutcome = vi.fn();
    const onError = vi.fn();
    (api.approveForkProposal as ReturnType<typeof vi.fn>).mockRejectedValue(
      new ConflictError({ error: 'already resolved', error_type: 'proposal_resolved' }),
    );
    const listMock = api.listForkProposals as ReturnType<typeof vi.fn>;
    // Initial: pending. Post-conflict refetch: resolved elsewhere (spawned).
    listMock.mockResolvedValueOnce([proposal({ status: 'pending' })]);
    listMock.mockResolvedValueOnce([
      proposal({ status: 'spawned', fork_conversation_id: 'fork-conv-9' }),
    ]);

    function ApproveHarness() {
      const fork = useForkProposals();
      if (!fork) return null;
      return (
        <button type="button" onClick={() => void fork.approve('prop-1')}>
          trigger-approve
        </button>
      );
    }

    render(
      <MemoryRouter>
        <ForkProposalsProvider ownerGeneration={1} conversationId="agent-1" onOutcome={onOutcome} onError={onError}>
          <ApproveHarness />
        </ForkProposalsProvider>
      </MemoryRouter>,
    );

    await waitFor(() => expect(listMock).toHaveBeenCalledTimes(1));
    await act(async () => {
      fireEvent.click(screen.getByText('trigger-approve'));
    });

    await waitFor(() => {
      expect(onOutcome).toHaveBeenCalledWith({ kind: 'already_resolved', ownerGeneration: 1 });
    });
    // A genuine resolution never surfaces a conflict error.
    expect(onError).not.toHaveBeenCalled();
  });
});


describe('conversation disclosure integration', () => {
  const source = '<details><summary>**Title**</summary>\n\nHidden target\n\n</details>\n\nOutside';

  it('renders a native summary and opens only for a body find match', () => {
    const message = agentMessage('details-find', [{ type: 'text', text: source }]);
    const renderMessage = (start: number, end: number) => <MemoryRouter><AgentMessage message={message} toolResults={new Map()} activeHighlight={{ owner: 'agent-text', fragmentId: 'agent-text-0', start, end }} /></MemoryRouter>;
    const { container, rerender } = render(renderMessage(0, 5));
    const details = container.querySelector('details')!;
    expect(details.open).toBe(false);
    expect(details.firstElementChild?.tagName).toBe('SUMMARY');
    const summary = details.querySelector('summary')!;
    summary.focus();
    expect(document.activeElement).toBe(summary);
    expect(summary).not.toHaveAttribute('role');
    expect(summary).not.toHaveAttribute('tabindex');
    rerender(renderMessage(13, 19));
    expect(details.open).toBe(true);
    expect(details.querySelector('mark')?.textContent).toBe('target');
    details.open = false;
    rerender(renderMessage(13, 19));
    expect(details.open).toBe(false);
    rerender(renderMessage(0, 5));
    expect(details.open).toBe(false);
    rerender(renderMessage(13, 19));
    expect(details.open).toBe(true);
    rerender(renderMessage(20, 27));
    expect(details.open).toBe(true);
  });

  it('reveals only the active Mermaid disclosure and preserves a manual close on updates', () => {
    const disclosure = (title: string, language: string) => `<details><summary>${title}</summary>\n\n\`\`\`${language}\ngraph TD; A[target] --> B[target]\n\`\`\`\n\n</details>`;
    const text = [disclosure('First target', 'mermaid'), disclosure('Second', 'mermaid'), disclosure('Ordinary', 'ts')].join('\n\n');
    const blocks: ContentBlock[] = [{ type: 'text', text }, { type: 'text', text }];
    const message = agentMessage('details-mermaid-find', blocks);
    const projection = buildAgentTextFragments(blocks, 'full', { forSearch: true })[0]!.semanticText;
    const start = projection.indexOf('target', projection.indexOf('graph'));
    const view = (offset?: number, fragmentId = 'agent-text-0') => <MemoryRouter><AgentMessage message={message} toolResults={new Map()} activeHighlight={offset === undefined ? null : { owner: 'agent-text', fragmentId, start: offset, end: offset + 6 }} /></MemoryRouter>;
    const { container, rerender } = render(view());
    const details = [...container.querySelectorAll('details')];
    expect(details).toHaveLength(6);
    expect(details.every(node => !node.open)).toBe(true);
    rerender(view(projection.indexOf('target')));
    expect(details[0]!.querySelector('summary mark')).toHaveTextContent('target');
    expect(details.every(node => !node.open)).toBe(true);
    rerender(view(start));
    expect(details.map(node => node.open)).toEqual([true, false, false, false, false, false]);
    const wrapper = details[0]!.querySelector('[data-viewer-find-active-target]')!;
    expect(wrapper).not.toBeNull();
    expect(wrapper.closest('details')).toHaveAttribute('open');
    expect(wrapper).toBeVisible();
    expect(wrapper.querySelector('[data-testid="mermaid-diagram"]')).not.toBeNull();
    expect(wrapper.textContent).not.toContain('[object Object]');
    details[0]!.open = false;
    rerender(view(start));
    expect(details.every(node => !node.open)).toBe(true);
    rerender(view(projection.indexOf('target', start + 6)));
    expect(details[0]!.open).toBe(true);
    details[0]!.open = false;
    rerender(view(start, 'agent-text-1'));
    expect(details.map(node => node.open)).toEqual([false, false, false, true, false, false]);
    expect(details[2]!.querySelector('[data-viewer-find-active-target]')).toBeNull();
    expect(details[2]).toHaveTextContent('graph TD; A[target] --> B[target]');
    details[3]!.open = false;
    rerender(view());
    expect(details.every(node => !node.open)).toBe(true);
    expect(container.querySelector('[data-viewer-find-active-target]')).toBeNull();
    rerender(view(start, 'agent-text-1'));
    expect(details[3]!.open).toBe(true);
  });

  it('promotes the complete streaming envelope once and preserves it across tail tokens', async () => {
    const view = (text: string) => <MemoryRouter><StreamingMessageView buffer={{ text, lastSequence: 1, startedAt: 0, requestId: 'disclosure' }} /></MemoryRouter>;
    const partial = '<details><summary>Title</summary>\n\nBody\n';
    const { container, rerender } = render(view(partial));
    await waitFor(() => expect(container.textContent).toContain('Body'));
    expect(container.querySelector('details')).toBeNull();
    const complete = partial + '\n```ts\nconst answer = 42;\n```\n\n</details>\n\n```js\n1\n```\n\nTail';
    rerender(view(complete));
    await waitFor(() => expect(container.querySelectorAll('details')).toHaveLength(1));
    const details = container.querySelector('details')!;
    expect(details.textContent).toContain('const answer = 42;');
    details.open = true;
    rerender(view(complete + ' grows'));
    await waitFor(() => expect(container.textContent).toContain('Tail grows'));
    expect(container.querySelector('details')).toBe(details);
    expect(details.open).toBe(true);
  });

  it('resolves ordinary forward references globally across streaming code chunks', async () => {
    const text = '[first][ref]\n\n```js\n1\n```\n\n[second][ref]\n\n[ref]: https://example.com';
    render(<MemoryRouter><StreamingMessageView buffer={{ text, lastSequence: 1, startedAt: 0, requestId: 'refs' }} /></MemoryRouter>);
    await waitFor(() => expect(screen.getByRole('link', { name: 'first' })).toHaveAttribute('href', 'https://example.com'));
    expect(screen.getByRole('link', { name: 'second' })).toHaveAttribute('href', 'https://example.com');
  });
});

describe('AgentMessage compact find reveal', () => {
  it('marks the exact occurrence in fully visible compact commentary', async () => {
    mockDensity = 'compact';
    const message = agentMessage('agent-find', [
      { type: 'text', text: 'first line\nhidden second line alpha target' },
    ]);
    const toolResults = new Map<string, Message>();
    const onRevealHandled = vi.fn();

    const { rerender } = render(
      <MemoryRouter>
        <AgentMessage
          message={message}
          toolResults={toolResults}
          unitKey="unit-find"
          revealRequest={null}
          activeHighlight={null}
          onRevealHandled={onRevealHandled}
        />
      </MemoryRouter>,
    );

    expect(screen.getByText(/first line/)).toBeInTheDocument();
    expect(screen.getByText(/hidden second line alpha target/)).toBeInTheDocument();

    rerender(
      <MemoryRouter>
        <AgentMessage
          message={message}
          toolResults={toolResults}
          unitKey="unit-find"
          revealRequest={{
            unitKey: 'unit-find',
            fragmentId: 'agent-text-0',
            revealTarget: { kind: 'agent-text', key: 'agent-text:unit-find:agent-text-0' },
            nonce: 1,
          }}
          activeHighlight={{ fragmentId: 'agent-text-0', start: 30, end: 42, owner: 'agent-text' }}
          onRevealHandled={onRevealHandled}
        />
      </MemoryRouter>,
    );

    await waitFor(() => expect(onRevealHandled).toHaveBeenCalled());
    expect(document.querySelector('[data-active-fragment-highlight]')?.textContent)
      .toContain('hidden second line alpha target');
    const highlight = document.querySelector('.viewer-find-inline-match--active');
    expect(highlight).not.toBeNull();
    expect(highlight).toHaveTextContent('alpha target');
  });
});

describe('published SVG placement', () => {
  it.each(['full', 'compact'] as const)('keeps one artifact visible in %s tool groups and inspection', (density) => {
    mockDensity = density;
    const owner = agentMessage('svg-owner', [{ type: 'tool_use', id: 'svg-use', name: 'present_svg', input: { path: '/staging/chart.svg' } }]);
    const output = toolMessage('svg-use', JSON.stringify({ artifact_id: 'svg-1', conversation_id: 'agent-1', title: 'Sizes', description: 'Measured directory sizes.', width: 800, height: 400, validation: 'accepted_static_svg' }));
    Element.prototype.scrollIntoView = vi.fn();
    render(<MemoryRouter><ToolOnlyAgentTurnGroup members={[{ kind: 'agent_turn', key: owner.message_id, agent: owner, toolResultsByUseId: new Map([['svg-use', output]]), isFirstInTurn: true }]} /></MemoryRouter>);
    expect(screen.getAllByRole('img', { name: 'Measured directory sizes.' })).toHaveLength(1);
    if (density === 'compact') {
      fireEvent.click(screen.getByRole('button', { name: /present_svg:.*expand tool detail/i }));
      expect(screen.getAllByRole('img', { name: 'Measured directory sizes.' })).toHaveLength(1);
      fireEvent.click(screen.getByRole('button', { name: 'Collapse expanded tool detail' }));
      expect(screen.getAllByRole('img', { name: 'Measured directory sizes.' })).toHaveLength(1);
    }
  });
});


describe('tool result ownership across repeated provider IDs', () => {
  const rounds = () => [1, 2].flatMap((round) => [
    agentMessage(`owner-${round}`, [{ type: 'tool_use', id: 'reused', name: 'present_svg', input: { path: `/chart-${round}.svg` } }], round * 2 - 1),
    { ...toolMessage('reused', JSON.stringify({ artifact_id: `svg-${round}`, conversation_id: 'agent-1', title: `Chart ${round}`, description: `Measured sizes ${round}`, width: 800, height: 400, validation: 'accepted_static_svg' }), round * 2), message_id: `owner-${round}-result` },
  ]);

  it.each(['full', 'compact'] as const)('preserves distinct chronological SVG references in %s density on live append and reload', (density) => {
    mockDensity = density;
    const messages = rounds();
    const grouped = (rows: Message[]) => {
      const unit = buildRenderUnits({ messages: rows, pendingMessages: [], convState: { type: 'idle' }, streamingHandle: null }).historicalUnits[0];
      if (unit?.kind !== 'tool_only_agent_turn_group') throw new Error('expected grouped tool turns');
      return <MemoryRouter><ToolOnlyAgentTurnGroup members={unit.members} /></MemoryRouter>;
    };
    const { rerender, unmount } = render(grouped(messages.slice(0, 2)));
    expect(screen.getByRole('img', { name: 'Measured sizes 1' })).toHaveAttribute('src', '/api/conversations/agent-1/svg-artifacts/svg-1');
    rerender(grouped(messages));
    expect(screen.getByRole('img', { name: 'Measured sizes 1' })).toHaveAttribute('src', '/api/conversations/agent-1/svg-artifacts/svg-1');
    expect(screen.getByRole('img', { name: 'Measured sizes 2' })).toHaveAttribute('src', '/api/conversations/agent-1/svg-artifacts/svg-2');
    unmount();
    render(grouped(messages));
    expect(screen.getAllByRole('img').map((img) => img.getAttribute('src'))).toEqual(['/api/conversations/agent-1/svg-artifacts/svg-1', '/api/conversations/agent-1/svg-artifacts/svg-2']);
  });

  it.each([false, true])('renders child-owned artifacts under a parent share context (full=%s) across live append and reload', (full) => {
    const messages = rounds();
    const transcript = (rows: Message[]) => <SvgArtifactAccessContext.Provider value={{ kind: 'share', token: 'parent-share-token' }}><SubAgentTranscript inline={{ type: 'ready', atom: { ...createInitialAtom(), messages: rows }, error: null }} running={false} full={full} /></SvgArtifactAccessContext.Provider>;
    const { rerender, unmount } = render(transcript(messages.slice(0, 2)));
    expect(screen.getByRole('img', { name: 'Measured sizes 1' })).toHaveAttribute('src', '/api/conversations/agent-1/svg-artifacts/svg-1');
    rerender(transcript(messages));
    const assertArtifacts = () => {
      expect(screen.getAllByRole('img').map((img) => img.getAttribute('src'))).toEqual(['/api/conversations/agent-1/svg-artifacts/svg-1', '/api/conversations/agent-1/svg-artifacts/svg-2']);
      expect(screen.getAllByRole('link', { name: 'Download SVG' }).map((link) => link.getAttribute('href'))).toEqual(['/api/conversations/agent-1/svg-artifacts/svg-1/download', '/api/conversations/agent-1/svg-artifacts/svg-2/download']);
      const outputs = document.querySelectorAll('.subagent-activity-output');
      expect(outputs).toHaveLength(2);
      expect(outputs[0]?.getAttribute('title')).toContain('svg-1');
      expect(outputs[1]?.getAttribute('title')).toContain('svg-2');
    };
    assertArtifacts();
    unmount();
    render(transcript(messages));
    assertArtifacts();
  });
});

it('renders launch-release-unknown with its retained handle and retry warning', () => {
  const { container } = render(<MemoryRouter><ToolUseBlock
    block={{ type: 'tool_use', id: 'release-unknown', name: 'bash', input: { cmd: 'side-effecting-command' } }}
    result={{ event_presentation: null, message_id: 'release-unknown-result', sequence_id: 2, conversation_id: 'c1', message_type: 'tool', created_at: '', content: { tool_use_id: 'release-unknown', result: JSON.stringify(bashLaunchReleaseUnknown), is_error: true } }}
    onOpenFile={undefined}
  /></MemoryRouter>);
  expect(container).toHaveTextContent('The command outcome is uncertain. Do not automatically retry.');
  expect(container).toHaveTextContent('bash-handle-42');
});

it.each(bashLaunchOutcomes)('renders full no-handle outcome $status / $launch_error', (response) => {
  const { container } = render(<MemoryRouter><ToolUseBlock
    block={{ type: 'tool_use', id: 'launch', name: 'bash', input: { cmd: response.cmd } }}
    result={{
      event_presentation: null, message_id: 'launch-result', sequence_id: 2,
      conversation_id: 'c1', message_type: 'tool', created_at: '',
      content: { tool_use_id: 'launch', result: JSON.stringify(response), is_error: response.status === 'outcome_unknown' },
    }}
    onOpenFile={undefined}
  /></MemoryRouter>);
  expect(container.querySelector('.bash-response')).not.toBeNull();
  expect(container.querySelector('.bash-status')).toHaveTextContent('no handle');
  expect(container).toHaveTextContent('No controllable handle; descendants unverified. Output capture incomplete.');
  expect(container).toHaveTextContent('retained-tail');
  expect(container.querySelector('.bash-handle')).toBeNull();
  if (response.status === 'outcome_unknown') {
    expect(container).toHaveTextContent('Do not automatically retry.');
    expect(container.querySelector('.bash-exit-code')).toBeNull();
    expect(container.querySelector('.bash-signal-number')).toBeNull();
  }
});
