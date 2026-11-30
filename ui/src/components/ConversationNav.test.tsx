import { act, fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ConversationNav as ConversationNavSurface } from './ConversationNav';
import type { RailExpansion } from './ConversationRail';
import { resolveConversationPaneLayout } from '../conversation/conversationPaneLayout';
import * as displayText from './chapterDisplayText';
import type { Chapter } from '../conversation/conversationChapters';
import { buildConversationChapters, chapterKey } from '../conversation/conversationChapters';
import type { HistoricalUnit } from '../conversation/renderUnits';

const chapters: Chapter[] = [
  { unitIndex: 0, kind: 'prompt', target: { kind: 'persisted', messageId: 'chapter-0', transcriptId: 'fixture' }, label: 'API prompt', sequenceId: 1, origin: { kind: 'user_api' } },
  { unitIndex: 1, kind: 'prose', followsUnlistedInput: false, target: { kind: 'persisted', messageId: 'chapter-1', transcriptId: 'fixture' }, label: 'Response', sequenceId: 2 },
  { unitIndex: 2, kind: 'prompt', target: { kind: 'persisted', messageId: 'chapter-2', transcriptId: 'fixture' }, label: 'Forwarded prompt', sequenceId: 3, origin: {
    kind: 'internal_conversation', source_call: null, product_conversation_id: 'source-product', transcript_id: 'source-row',
  } },
  { unitIndex: 3, kind: 'prompt', target: { kind: 'persisted', messageId: 'chapter-3', transcriptId: 'fixture' }, label: 'Event prompt', sequenceId: 4, origin: { kind: 'subscription_event', event_id: 'event-1' } },
  { unitIndex: 4, kind: 'prompt', target: { kind: 'persisted', messageId: 'chapter-4', transcriptId: 'fixture' }, label: 'Automatic prompt', sequenceId: 5, origin: { kind: 'system_generated' } },
  { unitIndex: 5, kind: 'prompt', target: { kind: 'persisted', messageId: 'chapter-5', transcriptId: 'fixture' }, label: 'Old prompt', sequenceId: 6 },
  { unitIndex: 6, kind: 'prompt', target: { kind: 'persisted', messageId: 'chapter-6', transcriptId: 'fixture' }, label: 'Remote API prompt', sequenceId: 7, origin: { kind: 'remote_api', instance_id: 'peer-1' } },
  { unitIndex: 7, kind: 'prompt', target: { kind: 'persisted', messageId: 'chapter-7', transcriptId: 'fixture' }, label: 'Remote conversation prompt', sequenceId: 8, origin: {
    kind: 'remote_conversation', instance_id: 'peer-1', product_conversation_id: 'remote-product', transcript_id: 'remote-row',
    source_call: { message_id: 'remote-message', tool_use_id: 'remote-call' },
  } },
  { unitIndex: 8, kind: 'prompt', target: { kind: 'persisted', messageId: 'chapter-8', transcriptId: 'fixture' }, label: 'Remote Coordinator prompt', sequenceId: 9, origin: {
    kind: 'remote_coordinator', instance_id: 'peer-2', product_conversation_id: 'coordinator-product', transcript_id: 'coordinator-row', source_call: null,
  } },
];

const surfaces = {
  strip: resolveConversationPaneLayout('compact', 390),
  rail: resolveConversationPaneLayout('desktop-wide', 1600),
};
const noneExpanded: ReadonlySet<string> = new Set();
let surface: keyof typeof surfaces = 'strip';
const ConversationNav = (props: Omit<React.ComponentProps<typeof ConversationNavSurface>, 'layout' | keyof RailExpansion>) =>
  <ConversationNavSurface {...props} layout={surfaces[surface]} expandedReplies={noneExpanded} onExpandedRepliesChange={vi.fn()} />;
/** The rail leaves the origin to the hover card and the accessible name. */
const labelled = (origin: string, text: string) => surface === 'strip' ? `${origin} · ${text}` : text;

describe.each(['strip', 'rail'] as const)('on the %s', (mounted) => {
beforeEach(() => { surface = mounted; });

describe('ConversationNav input provenance', () => {
  it('keeps the latest real prompt navigable across event bursts and reload', () => {
    const units: HistoricalUnit[] = ['human', 'event-1', 'event-2'].map((id, index) => ({
      kind: 'user', key: id, message: {
        event_presentation: null,
        message_id: id, conversation_id: 'continued-transcript', sequence_id: index + 1,
        message_type: 'user', content: { text: index === 0 ? 'Conversation event quoted by a human' : 'Watch notification' },
        created_at: '', origin: index === 0 ? { kind: 'user_api' } : { kind: 'subscription_event', event_id: id },
      },
    }));
    const onJump = vi.fn();
    const { rerender } = render(<ConversationNav chapters={buildConversationChapters(units)} activeChapterKey="human" onJump={onJump} />);
    expect(screen.getAllByRole('button')).toHaveLength(1);
    expect(screen.queryByText('Watch notification')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /User · API: Conversation event/ }));
    expect(onJump).toHaveBeenCalledWith(expect.objectContaining({ unitIndex: 0 }));
    rerender(<ConversationNav chapters={buildConversationChapters(JSON.parse(JSON.stringify(units)))} activeChapterKey="human" onJump={onJump} />);
    expect(screen.getAllByRole('button')).toHaveLength(1);
    expect(units).toHaveLength(3);
  });

  it('identifies persisted reminder inputs in chapter navigation', () => {
    render(<ConversationNav chapters={[{ unitIndex: 3, sequenceId: 4, kind: 'prompt', target: { kind: 'persisted', messageId: 'reminder-input', transcriptId: 'c' }, label: 'Inspect Safari', origin: { kind: 'scheduled_reminder', reminder_id: 'saved-id' } }]} activeChapterKey="reminder-input" onJump={vi.fn()} />);
    expect(screen.getByRole('button', { name: 'Saved reminder saved-id: Inspect Safari' })).toHaveClass('meta');
    expect(screen.getByRole('button')).toHaveTextContent(labelled('Scheduled reminder', 'Inspect Safari'));
  });

  it('distinguishes channels visually and accessibly without shifting the unit jump target', () => {
    const onJump = vi.fn();
    render(<ConversationNav chapters={chapters} activeChapterKey="chapter-2" onJump={onJump} />);
    const api = screen.getByRole('button', { name: 'User · API: API prompt' });
    const forwarded = screen.getByRole('button', { name: 'From conversation ID source-product · transcript ID source-row: Forwarded prompt' });
    expect(api).toHaveClass('user');
    expect(forwarded).toHaveClass('meta', 'active');
    expect(forwarded).toHaveTextContent(labelled('From conversation', 'Forwarded prompt'));
    expect(screen.getByRole('button', { name: 'Conversation event: Event prompt' })).toHaveClass('meta');
    expect(screen.getByRole('button', { name: 'System input: Automatic prompt' })).toHaveClass('meta');
    expect(screen.getByRole('button', { name: 'Unknown input: Old prompt' })).toHaveClass('meta');
    expect(screen.getByRole('button', { name: 'Remote API · instance ID peer-1: Remote API prompt' })).toHaveClass('meta');
    expect(screen.getByRole('button', { name: 'From remote conversation · instance ID peer-1 · conversation ID remote-product · transcript ID remote-row · source message remote-message · tool call remote-call: Remote conversation prompt' })).toHaveClass('meta');
    expect(screen.getByRole('button', { name: 'From remote Coordinator · instance ID peer-2 · conversation ID coordinator-product · transcript ID coordinator-row · source call unavailable: Remote Coordinator prompt' })).toHaveClass('meta');
    expect(screen.getByRole('button', { name: 'Assistant: Response' })).toHaveClass('assistant');
    fireEvent.keyDown(forwarded, { key: 'Enter' });
    expect(onJump).toHaveBeenCalledWith(expect.objectContaining({ unitIndex: 2 }));
  });
});

describe('label text', () => {
  it.each(['edit __init__.py and __main__.py', 'src/**/*.ts', '2*3*4', 'C:\\_foo\\*bar', '&amp;', '[foo]: http://bar', '1) first', '### x'])('shows the prompt %j as typed', (text) => {
    render(<ConversationNav chapters={[
      { kind: 'prompt', label: text, unitIndex: 0, sequenceId: 1, origin: { kind: 'user_api' }, target: { kind: 'persisted', messageId: 'a', transcriptId: 't' } },
    ]} activeChapterKey={null} onJump={vi.fn()} />);
    expect(screen.getByRole('button', { name: `User · API: ${text}` }).textContent).toBe(text);
  });

  it('shows prose text without Markdown syntax', () => {
    const source = '### Verifying **interrupted** tools';
    render(<ConversationNav chapters={[
      { kind: 'prose', followsUnlistedInput: false, label: source, unitIndex: 0, sequenceId: 1, target: { kind: 'persisted', messageId: 'a', transcriptId: 't' } },
    ]} activeChapterKey={null} onJump={vi.fn()} />);
    expect(screen.getByRole('button', { name: 'Assistant: Verifying interrupted tools' })).toHaveTextContent(/^Verifying interrupted tools$/);
  });

  it('does not derive chapter text again when only the active chapter changes', () => {
    const derive = vi.spyOn(displayText, 'proseDisplayText');
    const props = { chapters, onJump: vi.fn() };
    const { rerender } = render(<ConversationNav {...props} activeChapterKey={chapterKey(chapters[0]!)} />);
    const calls = derive.mock.calls.length;
    expect(calls).toBeGreaterThan(0);
    rerender(<ConversationNav {...props} activeChapterKey={chapterKey(chapters[1]!)} />);
    rerender(<ConversationNav {...props} chapters={[...chapters]} activeChapterKey={chapterKey(chapters[1]!)} />);
    expect(derive).toHaveBeenCalledTimes(calls);
    derive.mockRestore();
  });
});

describe('aggregate boundary navigation', () => {
  it('keeps an unloaded middle boundary after acquired prefix chapters and before the loaded tail', () => {
    const boundaries = [
      { represented_successor_opening_message_id: null, message_id: 'boundary-a', predecessor_transcript_row_id: 'a', successor_transcript_row_id: 'b', segment_ordinal: 0 },
      { represented_successor_opening_message_id: null, message_id: 'boundary-b', predecessor_transcript_row_id: 'b', successor_transcript_row_id: 'c', segment_ordinal: 1 },
    ];
    const chapters: Chapter[] = [
      { kind: 'prompt', label: 'Prefix A', unitIndex: 0, sequenceId: 1, target: { kind: 'persisted', messageId: 'prompt-a', transcriptId: 'a' } },
      { kind: 'boundary', label: 'Boundary A', unitIndex: 1, sequenceId: 2, messageId: 'boundary-a', transcriptId: 'a' },
      { kind: 'prompt', label: 'Prefix B', unitIndex: 2, sequenceId: 1, target: { kind: 'persisted', messageId: 'prompt-b', transcriptId: 'b' } },
      { kind: 'prompt', label: 'Tail C', unitIndex: 3, sequenceId: 20, target: { kind: 'persisted', messageId: 'prompt-c', transcriptId: 'c' } },
    ];
    render(<ConversationNav chapters={chapters} historyBoundaries={boundaries} activeChapterKey={null} onJump={vi.fn()} />);
    expect(screen.getAllByRole('button').map(button => button.textContent)).toEqual([labelled('Unknown input', 'Prefix A'), 'Boundary A', labelled('Unknown input', 'Prefix B'), 'Context 2 · load', labelled('Unknown input', 'Tail C')]);
  });

  it('uses one exact boundary identity before and after its chronological unit loads', () => {
    const boundary = { represented_successor_opening_message_id: null, message_id: 'exact-continuation', predecessor_transcript_row_id: 'predecessor', successor_transcript_row_id: 'successor', segment_ordinal: 0 };
    const jump = vi.fn();
    const boundaryJump = vi.fn();
    const { rerender } = render(<ConversationNav chapters={[]} activeChapterKey={null} onJump={jump} historyBoundaries={[boundary]} onJumpBoundary={boundaryJump} />);
    fireEvent.keyDown(screen.getByRole('button', { name: /Load context boundary/ }), { key: 'Enter' });
    expect(boundaryJump).toHaveBeenLastCalledWith('exact-continuation');
    const loaded = buildConversationChapters([{ kind: 'continuation', key: 'exact-continuation', message: {
      message_id: 'exact-continuation', conversation_id: 'predecessor', sequence_id: 42,
      message_type: 'continuation', content: { summary: 'summary stays in the transcript disclosure' }, created_at: '', event_presentation: null,
    } }]);
    rerender(<ConversationNav chapters={loaded} activeChapterKey={loaded[0]!.kind === 'boundary' ? loaded[0]!.messageId : null} onJump={jump} historyBoundaries={[boundary]} onJumpBoundary={boundaryJump} />);
    expect(screen.getAllByRole('button')).toHaveLength(1);
    const marker = screen.getByRole('button', { name: /Context boundary 1/ });
    expect(marker).toHaveClass('boundary', 'active');
    expect(marker).not.toHaveAccessibleName(/predecessor|successor|exact-continuation/);
    expect(marker).not.toHaveTextContent('summary stays');
    fireEvent.click(marker);
    expect(boundaryJump).toHaveBeenLastCalledWith('exact-continuation');
    expect(jump).not.toHaveBeenCalled();
  });
});

describe('ask navigation', () => {
  const target = { kind: 'persisted' as const, messageId: 'shared', transcriptId: 'c' };
  const prose: Chapter = { unitIndex: 1, kind: 'prose', followsUnlistedInput: false, target, label: 'Findings', sequenceId: 1 };
  const ask = (state: 'pending' | 'answered' | 'dismissed' | 'closed'): Chapter =>
    ({ unitIndex: 1, kind: 'ask', state, target, label: 'Which way?', sequenceId: 1 });

  it.each([
    ['pending', 'Question, waiting for an answer: Which way?'],
    ['answered', 'Question, answered: Which way?'],
    ['dismissed', 'Question, dismissed: Which way?'],
    ['closed', 'Question, closed: Which way?'],
  ] as const)('names and styles a %s ask', (state, name) => {
    render(<ConversationNav chapters={[ask(state)]} activeChapterKey={null} onJump={vi.fn()} />);
    const pill = screen.getByRole('button', { name });
    expect(pill).toHaveClass('ask', `ask-${state}`);
    expect(pill.closest('.pill-pinned') !== null).toBe(mounted === 'strip' && state === 'pending');
  });

  it.each(['pending', 'answered', 'dismissed', 'closed'] as const)('says a %s question in the rail card', (state) => {
    if (mounted !== 'rail') return;
    vi.useFakeTimers();
    try {
      render(<ConversationNav chapters={[ask(state)]} activeChapterKey={null} onJump={vi.fn()} />);
      fireEvent.pointerEnter(screen.getByRole('button'), { pointerType: 'mouse' });
      act(() => { vi.advanceTimersByTime(400); });
      expect(screen.getByRole('tooltip')).toHaveTextContent(`Question · ${state}`);
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps an ask and prose of one message as two stops with one active', () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const onJump = vi.fn();
    render(<ConversationNav chapters={[prose, ask('answered')]} activeChapterKey="ask:shared" onJump={onJump} />);
    const pills = screen.getAllByRole('button');
    expect(pills.map((pill) => pill.classList.contains('active'))).toEqual([false, true]);
    expect(error).not.toHaveBeenCalled();
    error.mockRestore();
    fireEvent.click(pills[1]!);
    expect(onJump).toHaveBeenCalledWith(ask('answered'));
  });

  it('orders a loaded ask with its segment, before later boundaries', () => {
    const boundaries = [
      { represented_successor_opening_message_id: null, message_id: 'boundary', predecessor_transcript_row_id: 'c', successor_transcript_row_id: 'd', segment_ordinal: 0 },
    ];
    render(<ConversationNav chapters={[ask('answered')]} historyBoundaries={boundaries} activeChapterKey={null} onJump={vi.fn()} />);
    expect(screen.getAllByRole('button').map((pill) => pill.getAttribute('aria-label'))).toEqual([
      'Question, answered: Which way?', 'Load context boundary 1',
    ]);
  });

  it('is never folded and ends a reply group', () => {
    const reply = (id: string, unitIndex: number): Chapter => ({
      unitIndex, kind: 'prose', followsUnlistedInput: false, label: id, sequenceId: unitIndex, target: { ...target, messageId: id },
    });
    render(<ConversationNav chapters={[reply('r1', 0), reply('r2', 1), { ...ask('answered'), unitIndex: 2 }, reply('r3', 3), reply('r4', 4)]} activeChapterKey={null} onJump={vi.fn()} />);
    const names = screen.getAllByRole('button').map((item) => item.getAttribute('aria-label'));
    expect(names).toEqual(mounted === 'rail'
      ? ['1 earlier reply', 'Assistant: r2', 'Question, answered: Which way?', '1 earlier reply', 'Assistant: r4']
      : ['Assistant: r1', 'Assistant: r2', 'Question, answered: Which way?', 'Assistant: r3', 'Assistant: r4']);
  });
});
});
