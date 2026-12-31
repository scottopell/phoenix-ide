import { useRef } from 'react';
import { FocusScopeProvider, useFocusScopeCommands } from '../hooks/useFocusScope';
import { InputArea, ConnectedInputArea } from './InputArea';
import { DraftStore } from '../conversation/DraftStore';
import { DraftContext } from '../conversation/DraftContext';
import { AgentMessage } from './MessageComponents';
import type { ComposerFocusRequest, ComposerQuickAction, InputAreaHandle } from './InputArea';
import type { ConversationState, Message, SkillEntry } from '../api';
import { api } from '../api';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useState } from 'react';
import { ChatInputAdmissionError, ExpansionError } from '../api';
import { setTestViewportWidth } from '../testFixtures/viewport';
import { composerConversation, RELEASE_CONVERSATION_ID } from '../testFixtures/composerConversations';
import { sendListAgain } from '../conversation/productConversationStreamDouble';
import { fromMarkdown } from 'mdast-util-from-markdown';
import type { FileAttachment, ImageData } from '../api';
function deferredSend() {
  let reject!: (error: Error) => void;
  const promise = new Promise<void>((_resolve, rejectPromise) => { reject = rejectPromise; });
  return { send: vi.fn(() => promise), reject };
}

const rejectedFile: FileAttachment = {
  original_name: 'notes.txt', stored_path: '/uploads/a/notes.txt', media_type: 'text/plain', size_bytes: 42,
};

function RecoveryHarness({ send, scope = 'a', cwd, initialDraft = '  /broken-skill\n', initialImages = [], literalText = false }: {
  send: (text: string, images: ImageData[], files: FileAttachment[]) => Promise<void>;
  scope?: string;
  cwd?: string;
  initialDraft?: string;
  initialImages?: ImageData[];
  literalText?: boolean;
}) {
  const [draft, setDraft] = useState(initialDraft);
  const [images, setImages] = useState<ImageData[]>(initialImages);
  const [files, setFiles] = useState<FileAttachment[]>([rejectedFile]);
  return <InputArea literalText={literalText} cwd={cwd} scopeKey={scope} uploadConversationId={scope} convState={idleState}
    draft={draft} onDraftChange={setDraft} images={images} setImages={setImages}
    files={files} setFiles={setFiles} isOffline={false} failedMessages={[]}
    onSend={send} onCancel={() => {}} onRetry={() => {}} />;
}

function ConnectedRecoveryHarness({ store, send, scope = 'a', initialFiles = [rejectedFile], quickAction }: {
  store: DraftStore;
  quickAction?: ComposerQuickAction;
  send: (text: string, images: ImageData[], files: FileAttachment[]) => Promise<void>;
  scope?: string;
  initialFiles?: FileAttachment[];
}) {
  const [images, setImages] = useState<ImageData[]>([]);
  const [files, setFiles] = useState<FileAttachment[]>(initialFiles);
  return <DraftContext.Provider value={store}>
    <button onClick={() => setFiles([{ ...rejectedFile, original_name: 'new.txt', stored_path: '/uploads/a/new.txt' }])}>Attach newer file</button>
    <ConnectedInputArea quickAction={quickAction} slug={scope} cwd={undefined} scopeKey={scope} uploadConversationId={scope} convState={idleState}
      images={images} setImages={setImages} files={files} setFiles={setFiles}
      isOffline={false} failedMessages={[]} onSend={send} onCancel={() => {}} onRetry={() => {}} />
  </DraftContext.Provider>;
}

async function rejectExpansion(pending: ReturnType<typeof deferredSend>) {
  await act(async () => pending.reject(new ExpansionError({ error: 'Skill failed', error_type: 'skill_invocation_failed', reference: '/broken-skill' })));
}

describe('editable annotation cards', () => {
  // Without a transcript there is no margin, so notes are reached through the sheet.
  const openNote = (number: number) => {
    fireEvent.click(document.querySelector('.draft-annotation-chip')!);
    fireEvent.click(screen.getByRole('button', { name: new RegExp(`^(Edit|Inspect) annotation ${number}$`) }));
  };
  const closeNote = () => {
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    fireEvent.click(screen.getByRole('button', { name: 'Done' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  };
  beforeEach(() => setTestViewportWidth(1440));
  afterEach(() => setTestViewportWidth(1024));

  const source = { messageId: 'answer', sequenceId: 2, occurrenceToken: 'earlier:answer', quote: 'Selected passage' };

  it('submits edited comments and preserves new draft work while that submission completes', async () => {
    const store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: 'General feedback' });
    const annotations = store.annotations.forScope('a');
    annotations.add({ source, body: 'Original comment' });
    let complete!: () => void;
    const send = vi.fn(() => new Promise<void>(resolve => { complete = resolve; }));
    render(<ConnectedRecoveryHarness store={store} send={send} />);
    openNote(1);
    fireEvent.change(screen.getByRole('textbox', { name: 'Annotation 1 comment' }), { target: { value: 'Edited in composer' } });
    closeNote();
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(send).toHaveBeenCalledWith('General feedback\n\nRegarding message #2 (earlier:answer):\n\n```text\nSelected passage\n```\n\nEdited in composer', [], [rejectedFile]);
    openNote(1);
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Delete annotation' })).toBeDisabled();
    closeNote();
    act(() => {
      annotations.add({ source, body: 'Next annotation' });
      store.dispatch('a', { type: 'set_draft', text: 'Next message' });
    });
    await act(async () => complete());
    expect(annotations.getSnapshot().map(item => item.body)).toEqual(['Next annotation']);
    expect(store.getSnapshot('a').draft).toBe('Next message');
  });

  it('retains editable cards and restores text when delivery admission rejects', async () => {
    const store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: 'General feedback' });
    const annotations = store.annotations.forScope('a');
    annotations.add({ source, body: 'Retain me' });
    const pending = deferredSend();
    render(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await act(async () => pending.reject(new Error('Destination unavailable')));
    expect(store.getSnapshot('a').draft).toBe('General feedback');
    openNote(1);
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toBeEnabled();
    expect(screen.getByRole('textbox', { name: 'Annotation 1 comment' })).toHaveValue('Retain me');
    expect(annotations.getSnapshot()[0]!.submission).toBeNull();
  });

  it('sends a quick action without submitting any of the ordinary draft or annotations', async () => {
    const store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: 'Separate ordinary draft' });
    const annotations = store.annotations.forScope('a');
    annotations.add({ source, body: 'Unsent annotation for my separate draft.' });
    const original = annotations.getSnapshot();
    const send = vi.fn().mockResolvedValue(undefined);
    render(<ConnectedRecoveryHarness store={store} send={send} quickAction={{ label: 'Check in & drive', compactLabel: 'Check in', prompt: 'Brief me' }} />);
    fireEvent.click(screen.getByRole('button', { name: 'Check in & drive' }));
    await waitFor(() => expect(send).toHaveBeenCalledOnce());
    expect(send).toHaveBeenCalledWith('Brief me', [], []);
    expect(store.getSnapshot('a').draft).toBe('Separate ordinary draft');
    expect(annotations.getSnapshot()).toBe(original);
    fireEvent.click(document.querySelector('.draft-annotation-chip')!);
    expect(screen.getByRole('button', { name: 'Edit annotation 1' })).toHaveTextContent('Unsent annotation for my separate draft.');
  });

  it('supports annotation-only messages and removal without changing ordinary draft text', async () => {
    const store = new DraftStore();
    const annotations = store.annotations.forScope('a');
    annotations.add({ source, body: 'Only annotation' });
    const send = vi.fn().mockResolvedValue(undefined);
    render(<ConnectedRecoveryHarness store={store} send={send} initialFiles={[]} />);
    openNote(1);
    fireEvent.click(screen.getByRole('button', { name: 'Delete annotation' }));
    expect(annotations.getSnapshot()).toEqual([]);
    act(() => annotations.add({ source, body: 'Only annotation' }));
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await waitFor(() => expect(annotations.getSnapshot()).toEqual([]));
    expect(send.mock.calls[0]![0]).toContain('Only annotation');
    expect(store.getSnapshot('a').draft).toBe('');
  });
});

describe('InputArea rejected submission ownership', () => {
  it('restores text and attachments on a local admission error', async () => {
    const pending = deferredSend();
    render(<RecoveryHarness send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await act(async () => pending.reject(new ChatInputAdmissionError('Chat input is unavailable')));
    expect(screen.getByRole('textbox')).toHaveValue('  /broken-skill\n');
    expect(screen.getByText('notes.txt')).toBeInTheDocument();
  });

  it('clears a literal-mode admission error when the draft changes', async () => {
    const pending = deferredSend();
    render(<RecoveryHarness send={pending.send} literalText />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await act(async () => pending.reject(new ChatInputAdmissionError('Text only')));
    expect(screen.getByRole('button', { name: 'Send message' })).toBeDisabled();
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'corrected' } });
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Send message' })).toBeEnabled();
  });

  it('restores raw text and attachments to an untouched cleared composer', async () => {
    const pending = deferredSend();
    render(<RecoveryHarness send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(screen.getByRole('textbox')).toHaveValue('');
    await rejectExpansion(pending);
    expect(screen.getByRole('textbox')).toHaveValue('  /broken-skill\n');
    expect(screen.getByText('notes.txt')).toBeInTheDocument();
  });

  it('preserves whitespace and both image and file payloads on an attachment-only rejection', async () => {
    const pending = deferredSend();
    const image = { media_type: 'image/png', data: 'YWJj' };
    render(<RecoveryHarness send={pending.send} initialDraft={'  \n'} initialImages={[image]} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(pending.send).toHaveBeenCalledWith('', [image], [rejectedFile]);
    await rejectExpansion(pending);
    expect(screen.getByRole('textbox')).toHaveValue('  \n');
    expect(screen.getByAltText('Attachment 1')).toBeInTheDocument();
    expect(screen.getByLabelText('Attached files')).toHaveTextContent('notes.txt');
  });

  it('keeps newer text separate and offers explicit recovery after it is cleared', async () => {
    const pending = deferredSend();
    render(<RecoveryHarness send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'newer draft' } });
    await rejectExpansion(pending);
    expect(screen.getByRole('textbox')).toHaveValue('newer draft');
    expect(screen.getByRole('button', { name: 'Send message' })).toBeEnabled();
    fireEvent.click(screen.getByText('Unsent message'));
    expect(screen.getByRole('button', { name: 'Restore unsent message' })).toBeDisabled();
    expect(screen.queryByLabelText('Attached files')).not.toBeInTheDocument();
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '' } });
    fireEvent.click(screen.getByRole('button', { name: 'Restore unsent message' }));
    expect(screen.getByRole('textbox')).toHaveValue('  /broken-skill\n');
    expect(screen.getByLabelText('Attached files')).toHaveTextContent('notes.txt');
  });

  it('does not auto-restore after typing and deleting back to empty (ABA)', async () => {
    const pending = deferredSend();
    render(<RecoveryHarness send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'newer' } });
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '' } });
    await rejectExpansion(pending);
    expect(screen.getByRole('textbox')).toHaveValue('');
    expect(screen.getByText('Unsent message')).toBeInTheDocument();
  });

  it('uses the atomic store revision even when external insertion and deletion have not rendered', async () => {
    const pending = deferredSend();
    const store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: 'original' });
    render(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await act(async () => {
      store.dispatch('a', { type: 'append_draft', text: 'external' });
      store.dispatch('a', { type: 'clear_draft' });
      pending.reject(new ExpansionError({ error: 'Skill failed', error_type: 'skill_invocation_failed', reference: '/broken-skill' }));
    });
    expect(screen.getByRole('textbox')).toHaveValue('');
    expect(store.getRejected('a')).toHaveLength(1);
  });

  it.each([false, true])('keeps late rejection on its original conversation (return before rejection: %s)', async returnFirst => {
    const pending = deferredSend();
    const store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: 'original A' });
    store.dispatch('b', { type: 'set_draft', text: 'draft B' });
    const view = render(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    view.rerender(<ConnectedRecoveryHarness store={store} send={pending.send} scope="b" />);
    if (returnFirst) view.rerender(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    await rejectExpansion(pending);
    expect(store.getSnapshot('a').draft).toBe('');
    expect(store.getSnapshot('b').draft).toBe('draft B');
    expect(store.getRejected('a')[0]?.files).toEqual([rejectedFile]);
    expect(store.getRejected('b')).toEqual([]);
    if (!returnFirst) {
      expect(screen.getByRole('textbox')).toHaveValue('draft B');
      expect(screen.queryByText('Unsent message')).not.toBeInTheDocument();
      expect(screen.queryByLabelText('Attached files')).not.toBeInTheDocument();
      view.rerender(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    }
    expect(screen.getByText('Unsent message')).toBeInTheDocument();
    expect(screen.getByRole('textbox')).toHaveValue('');
  });

  it.each(['', 'new conversation draft'])('does not resurrect a pending send after hard-delete (fresh draft: %j)', async freshDraft => {
    const pending = deferredSend();
    const store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: '  deleted /broken-skill\n' });
    render(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(pending.send).toHaveBeenCalledWith('deleted /broken-skill', [], [rejectedFile]);

    act(() => {
      // The hard-delete cascade removes the draft lifetime, not just its text.
      store.remove('a');
      if (freshDraft) store.dispatch('a', { type: 'set_draft', text: freshDraft });
    });
    const freshRevision = store.getSnapshot('a');
    await rejectExpansion(pending);

    expect(store.getSnapshot('a')).toBe(freshRevision);
    expect(store.getRejected('a')).toEqual([]);
    expect(screen.getByRole('textbox')).toHaveValue(freshDraft);
    expect(screen.queryByText('Unsent message')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Attached files')).not.toBeInTheDocument();
  });

  it('retains a rejection across unmount and restores attachments only on explicit recovery', async () => {
    const pending = deferredSend();
    const store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: 'original' });
    const view = render(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    view.unmount();
    await rejectExpansion(pending);
    expect(store.getRejected('a')).toHaveLength(1);
    render(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Remove attachment notes.txt' }));
    fireEvent.click(screen.getByText('Unsent message'));
    fireEvent.click(screen.getByRole('button', { name: 'Restore unsent message' }));
    expect(screen.getByRole('textbox')).toHaveValue('original');
    expect(screen.getByLabelText('Attached files')).toHaveTextContent('notes.txt');
    expect(store.getRejected('a')).toEqual([]);
  });

  it('does not replace newer attachments and permits copying the rejected raw text', async () => {
    const pending = deferredSend();
    const store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: '  original\n' });
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    render(<ConnectedRecoveryHarness store={store} send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    fireEvent.click(screen.getByRole('button', { name: 'Attach newer file' }));
    await rejectExpansion(pending);
    expect(screen.getByRole('textbox')).toHaveValue('');
    expect(screen.getByLabelText('Attached files')).toHaveTextContent('new.txt');
    expect(screen.getByLabelText('Attached files')).not.toHaveTextContent('notes.txt');
    fireEvent.click(screen.getByText('Unsent message'));
    expect(screen.getByRole('button', { name: 'Restore unsent message' })).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Copy text' }));
    expect(copy).toHaveBeenCalledWith('  original\n');
  });

  it('keeps multiple out-of-order rejections independently recoverable', async () => {
    const first = deferredSend();
    const second = deferredSend();
    const send = vi.fn().mockImplementationOnce(first.send).mockImplementationOnce(second.send);
    render(<RecoveryHarness send={send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'second' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await rejectExpansion(first);
    expect(screen.getByRole('textbox')).toHaveValue('');
    await rejectExpansion(second);
    expect(screen.getByRole('textbox')).toHaveValue('second');
    expect(screen.getAllByText('Unsent message')).toHaveLength(1);
    expect(screen.queryByLabelText('Attached files')).not.toBeInTheDocument();
  });

  it('does not change transport failure handling', async () => {
    const pending = deferredSend();
    render(<RecoveryHarness send={pending.send} />);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await act(async () => pending.reject(new Error('offline')));
    expect(screen.getByRole('textbox')).toHaveValue('');
    expect(screen.queryByText('Unsent message')).not.toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

});

const idleState: ConversationState = { type: 'idle' };

interface InputAreaTestProps {
  cwd: string | undefined;
  scopeKey?: string | undefined;
  convState?: ConversationState;
  draft?: string;
  onDraftChange?: (text: string) => void;
  onCancel?: () => void;
  onSend?: (text: string, images: ImageData[], files: FileAttachment[]) => void;
  focusRequest?: ComposerFocusRequest | null;
  quickAction?: ComposerQuickAction;
}

function renderInput({
  cwd,
  scopeKey,
  convState = idleState,
  draft = '',
  onDraftChange = () => {},
  onCancel = () => {},
  onSend = () => {},
  focusRequest,
  quickAction,
}: InputAreaTestProps) {
  const focusProps = focusRequest === undefined ? {} : { focusRequest };
  return render(
    <InputArea
      cwd={cwd}
      scopeKey={scopeKey ?? cwd}
      uploadConversationId={scopeKey ?? cwd}
      convState={convState}
      images={[]}
      setImages={() => {}}
      isOffline={false}
      failedMessages={[]}
      draft={draft}
      onDraftChange={onDraftChange}
      {...focusProps}
      quickAction={quickAction ? { ...quickAction, send: () => onSend(quickAction.prompt, [], []) } : undefined}
      onSend={onSend}
      onCancel={onCancel}
      onRetry={() => {}}
    />,
  );
}

describe('InputArea controlled-draft contract', () => {
  it('renders the draft prop and re-renders when the prop changes', () => {
    const { rerender } = renderInput({ cwd: 'conv-a', draft: 'draft A' });
    const textarea = screen.getByRole('textbox') as HTMLTextAreaElement;
    expect(textarea.value).toBe('draft A');

    rerender(
      <InputArea
        cwd="conv-b"
        scopeKey="conv-b"
        uploadConversationId="conv-b"
        convState={idleState}
        images={[]}
        setImages={() => {}}
        isOffline={false}
        failedMessages={[]}
        draft="draft B"
        onDraftChange={() => {}}
        onSend={() => {}}
        onCancel={() => {}}
        onRetry={() => {}}
      />,
    );

    expect(textarea.value).toBe('draft B');
  });

  it('clears autocomplete and skill-hint state when the composer scope changes within one cwd', async () => {
    // Two conversations in the same repo share a `cwd` but have distinct
    // `scopeKey`s. Switching between them must reset transient autocomplete /
    // skill-hint state rather than leak it across conversations.
    const skills: SkillEntry[] = [
      {
        name: 'review',
        description: 'Review changes',
        argument_hint: '<path>',
        source: 'project',
        path: '/repo/.agents/skills/review/SKILL.md',
      },
    ];
    vi.spyOn(api, 'listProjectSkills').mockResolvedValue({ skills });

    let currentDraft = '';
    const onDraftChange = vi.fn((text: string) => {
      currentDraft = text;
    });

    const { rerender } = renderInput({
      cwd: '/repo',
      scopeKey: 'conv-a',
      draft: currentDraft,
      onDraftChange,
    });
    const textarea = screen.getByRole('textbox') as HTMLTextAreaElement;

    fireEvent.change(textarea, { target: { value: '/r' } });
    rerender(
      <InputArea
        cwd="/repo"
        scopeKey="conv-a"
        uploadConversationId="conv-a"
        convState={idleState}
        images={[]}
        setImages={() => {}}
        isOffline={false}
        failedMessages={[]}
        draft={currentDraft}
        onDraftChange={onDraftChange}
        onSend={() => {}}
        onCancel={() => {}}
        onRetry={() => {}}
      />,
    );
    expect(await screen.findByRole('listbox', { name: '/ autocomplete' })).toBeInTheDocument();

    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter', isComposing: true });
    expect(onDraftChange).not.toHaveBeenCalledWith('/review ');

    fireEvent.click(screen.getByRole('option', { name: /review/ }));
    expect(screen.getByText('<path>')).toBeInTheDocument();

    // Same cwd, different conversation: transient state must reset.
    rerender(
      <InputArea
        cwd="/repo"
        scopeKey="conv-b"
        uploadConversationId="conv-b"
        convState={idleState}
        images={[]}
        setImages={() => {}}
        isOffline={false}
        failedMessages={[]}
        draft=""
        onDraftChange={() => {}}
        onSend={() => {}}
        onCancel={() => {}}
        onRetry={() => {}}
      />,
    );

    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
    expect(screen.queryByText('<path>')).not.toBeInTheDocument();
  });
});

describe('InputArea conversation autocomplete', () => {
  const otherId = '2fec338b-cf82-4ad3-aa37-3a8fa7a8db93';

  afterEach(() => vi.restoreAllMocks());

  it('keeps the keyboard selection attached to its product UUID when duplicate titles reorder', async () => {
    const title = 'Release [API] \\ *ops* &amp; audit';
    const first = composerConversation(RELEASE_CONVERSATION_ID, title);
    const second = composerConversation(otherId, title);
    const response = { product_conversations: [first, second], coordinator: null, history_count: 0 };
    const listing = vi.spyOn(api, 'listProductConversations').mockResolvedValue(response);
    const send = vi.fn(async () => {});
    render(<RecoveryHarness send={send} initialDraft="" />);
    expect(listing).not.toHaveBeenCalled();
    const field = screen.getByRole('textbox') as HTMLTextAreaElement;
    const before = 'Compare @release [API]';
    const after = ' against production.';
    fireEvent.change(field, { target: { value: before + after, selectionStart: before.length, selectionEnd: before.length } });
    expect(await screen.findAllByRole('option', { name: /Release \[API\]/ })).toHaveLength(2);
    expect(listing).toHaveBeenCalledWith(undefined, 'open');
    fireEvent.keyDown(field, { key: 'ArrowDown' });
    expect(screen.getByRole('option', { name: new RegExp(otherId), selected: true })).toBeInTheDocument();

    listing.mockResolvedValue({ ...response, product_conversations: [second, first] });
    await act(sendListAgain);
    expect(screen.getByRole('option', { name: new RegExp(otherId), selected: true })).toBeInTheDocument();
    fireEvent.keyDown(field, { key: 'Enter' });

    expect(send).not.toHaveBeenCalled();
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
    expect(field.value).toBe(`Compare [Release \\[API\\] \\\\ \\*ops\\* \\&amp; audit](@conv:${otherId}) against production.`);
    expect(fromMarkdown(field.value).children[0]).toMatchObject({
      type: 'paragraph',
      children: [
        { type: 'text', value: 'Compare ' },
        { type: 'link', url: `@conv:${otherId}`, children: [{ type: 'text', value: title }] },
        { type: 'text', value: after },
      ],
    });
  });

  it.each(['@', '@conv:'])('finds a title containing an email after %s', async prefix => {
    const title = 'Review alice@example.com';
    vi.spyOn(api, 'listProductConversations').mockResolvedValue({
      product_conversations: [composerConversation(RELEASE_CONVERSATION_ID, title)],
      coordinator: null, history_count: 0,
    });
    const send = vi.fn(async () => {});
    render(<RecoveryHarness send={send} initialDraft="" />);
    const field = screen.getByRole('textbox');
    fireEvent.change(field, { target: { value: `See ${prefix}${title}` } });
    fireEvent.click(await screen.findByRole('option', { name: new RegExp(RELEASE_CONVERSATION_ID) }));
    expect(field).toHaveValue(`See [${title}](@conv:${RELEASE_CONVERSATION_ID}) `);
    expect(send).not.toHaveBeenCalled();
  });

  it('keeps a slash command after Unicode whitespace inside the link label', async () => {
    const title = 'Review\u0085/rollout ./results';
    vi.spyOn(api, 'listProductConversations').mockResolvedValue({
      product_conversations: [composerConversation(RELEASE_CONVERSATION_ID, title)],
      coordinator: null, history_count: 0,
    });
    render(<RecoveryHarness send={vi.fn(async () => {})} initialDraft="" />);
    const field = screen.getByRole('textbox');
    fireEvent.change(field, { target: { value: `See @${RELEASE_CONVERSATION_ID}` } });
    fireEvent.click(await screen.findByRole('option', { name: new RegExp(RELEASE_CONVERSATION_ID) }));
    expect(field).toHaveValue(`See [Review \\/rollout .\\/results](@conv:${RELEASE_CONVERSATION_ID}) `);
  });

  it('does not search inside a plain email or an existing link destination', () => {
    const listing = vi.spyOn(api, 'listProductConversations');
    render(<RecoveryHarness send={vi.fn(async () => {})} initialDraft="" />);
    const field = screen.getByRole('textbox');
    fireEvent.change(field, { target: { value: 'Mail alice@example.com' } });
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
    fireEvent.change(field, { target: { value: '[Release](@conv:1234' } });
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
    expect(listing).not.toHaveBeenCalled();
  });

  it('bounds discovery to the 100 newest open rows and matches by UUID as well as title', async () => {
    const recent = Array.from({ length: 99 }, (_, index) => composerConversation(
      `c547cf60-ab40-4333-87b8-${index.toString(16).padStart(12, '0')}`, `Change ${index + 1}`,
    ));
    const older = composerConversation(otherId, 'Older than the search window');
    const target = composerConversation(RELEASE_CONVERSATION_ID, 'Release retrospective');
    const closed = { ...composerConversation('e67d2d3b-30d7-4f04-9e9d-22f3dc4dfd0c', 'Closed retrospective'), lifecycle: { state: 'history' } } as const;
    const listing = vi.spyOn(api, 'listProductConversations').mockResolvedValue({
      product_conversations: [closed, ...recent, target, older], coordinator: null, history_count: 1,
    });
    const send = vi.fn(async () => {});
    render(<RecoveryHarness send={send} initialDraft="" />);
    const field = screen.getByRole('textbox');
    fireEvent.change(field, { target: { value: '@' } });
    expect(await screen.findAllByRole('option')).toHaveLength(20);
    fireEvent.change(field, { target: { value: '@Older than' } });
    expect(screen.queryAllByRole('option')).toEqual([]);
    fireEvent.change(field, { target: { value: '@Closed retrospective' } });
    expect(screen.queryAllByRole('option')).toEqual([]);
    fireEvent.change(field, { target: { value: `@conv:${RELEASE_CONVERSATION_ID.toUpperCase()}` } });
    expect(screen.getByRole('option', { name: /Release retrospective/ })).toHaveAttribute('aria-selected', 'true');
    expect(listing).toHaveBeenCalledOnce();
    fireEvent.keyDown(field, { key: 'Tab' });
    expect(field).toHaveValue(`[Release retrospective](@conv:${RELEASE_CONVERSATION_ID}) `);
    expect(send).not.toHaveBeenCalled();
  });

  it('keeps a subsequent ./ token in file autocomplete and inserts a literal path', async () => {
    const listing = vi.spyOn(api, 'listProductConversations');
    const search = vi.spyOn(api, 'searchProjectFiles').mockResolvedValue({
      items: [{ path: 'src/main.rs', viewer: { kind: 'text', category: 'code' } }],
    });
    const send = vi.fn(async () => {});
    render(<RecoveryHarness cwd="/repo" send={send} initialDraft="" />);
    const field = screen.getByRole('textbox');
    fireEvent.change(field, { target: { value: 'Ask @ops to review ./src/m' } });
    const option = await screen.findByRole('option', { name: 'src/main.rs' });
    expect(screen.getByRole('listbox', { name: './ autocomplete' })).toContainElement(option);
    expect(search.mock.calls[0]?.slice(0, 2)).toEqual(['/repo', 'src/m']);
    expect(listing).not.toHaveBeenCalled();
    fireEvent.click(option);
    expect(field).toHaveValue('Ask @ops to review ./src/main.rs ');
    expect(send).not.toHaveBeenCalled();
  });

  it.each([false, true])('sends @ text unchanged after Escape or from a literal composer (literal=%s)', async literalText => {
    const listing = vi.spyOn(api, 'listProductConversations').mockResolvedValue({
      product_conversations: [composerConversation(RELEASE_CONVERSATION_ID, 'Release retrospective')],
      coordinator: null, history_count: 0,
    });
    const send = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
    render(<RecoveryHarness send={send} initialDraft="" literalText={literalText} />);
    const field = screen.getByRole('textbox');
    fireEvent.change(field, { target: { value: 'Email ops@release' } });
    expect(listing).not.toHaveBeenCalled();
    fireEvent.change(field, { target: { value: 'Ask @release' } });
    if (!literalText) {
      expect(await screen.findByRole('option', { name: /Release retrospective/ })).toBeInTheDocument();
      fireEvent.keyDown(field, { key: 'Escape' });
    } else {
      expect(listing).not.toHaveBeenCalled();
    }
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
    expect(field).toHaveValue('Ask @release');
    await act(async () => { fireEvent.keyDown(field, { key: 'Enter' }); });
    expect(send.mock.calls[0]?.[0]).toBe('Ask @release');
  });
});

describe('InputArea quick action', () => {
  it('sends its prompt through the normal onSend callback without replacing the draft', () => {
    const onSend = vi.fn();
    const prompt = 'Summarize current work. Do not send messages or change anything.';
    renderInput({
      cwd: undefined,
      draft: 'keep my draft',
      onSend,
      quickAction: {
        label: 'Brief me on current work',
        compactLabel: 'Brief me',
        prompt,
      },
    });

    fireEvent.click(screen.getByRole('button', { name: 'Brief me on current work' }));

    expect(onSend).toHaveBeenCalledOnce();
    expect(onSend).toHaveBeenCalledWith(prompt, [], []);
    expect(screen.getByRole('textbox')).toHaveValue('keep my draft');
    const actionGroup = document.querySelector('.input-inline-actions');
    const button = screen.getByRole('button', { name: 'Brief me on current work' });
    expect(actionGroup).toContainElement(button);
    expect(button).toHaveAttribute('title', 'Brief me on current work');
    expect(button).toContainHTML('svg');
  });
});

describe('InputArea compact composer layout', () => {
  it('starts at one row and keeps the 120px auto-grow cap styles', () => {
    renderInput({ cwd: 'conv-grow', draft: '' });
    const textarea = screen.getByRole('textbox') as HTMLTextAreaElement;

    expect(textarea).toHaveAttribute('rows', '1');
  });

  it('uses steering copy when the agent is working', () => {
    renderInput({
      cwd: 'conv-working',
      convState: { type: 'llm_requesting', attempt: 1 },
      draft: '',
    });

    expect(screen.getByRole('textbox')).toHaveAttribute('placeholder', 'Steer the agent…');
    expect(screen.getByRole('button', { name: 'Stop' })).toBeInTheDocument();
    const steer = screen.getByRole('button', { name: 'Steer' });
    expect(steer).toHaveAttribute('title', 'Steer (applied at next step) (Enter)');
    expect(screen.queryByRole('button', { name: /queue/i })).not.toBeInTheDocument();
  });

  it('uses the short steering placeholder at phone width', () => {
    vi.spyOn(window, 'matchMedia').mockImplementation((query) => ({
      matches: query === '(width <= 480px)',
      media: query,
      onchange: null,
      addListener: vi.fn(), removeListener: vi.fn(), addEventListener: vi.fn(), removeEventListener: vi.fn(), dispatchEvent: vi.fn(),
    }));
    try {
      renderInput({
        cwd: 'conv-working-phone',
        convState: { type: 'llm_requesting', attempt: 1 },
        draft: '',
      });

      expect(screen.getByRole('textbox')).toHaveAttribute('placeholder', 'Steer…');
      const steer = screen.getByRole('button', { name: 'Steer' });
      expect(steer).toHaveAttribute('title', 'Steer (applied at next step) (Enter)');
    } finally {
      vi.restoreAllMocks();
    }
  });

  it.each<ConversationState>([
    { type: 'awaiting_recovery', message: 'm', recovery_kind: 'credential', resume: { type: 'conversation_turn' } },
    { type: 'provisioning', prompt: 'hello' },
  ])('uses a neutral busy placeholder when the working state cannot accept a steering message ($type)', (convState) => {
    renderInput({ cwd: `conv-busy-${convState.type}`, convState, draft: '' });

    expect(screen.getByRole('textbox')).toHaveAttribute('placeholder', 'Agent is busy…');
    expect(screen.queryByRole('button', { name: 'Steer' })).not.toBeInTheDocument();
  });

  it('shows the quick action again once the agent returns to idle', () => {
    const quickAction = { label: 'Brief me on current work', compactLabel: 'Brief me', send: () => {} };
    const props = {
      cwd: 'conv-quick-return', scopeKey: 'conv-quick-return', uploadConversationId: 'conv-quick-return',
      images: [], setImages: () => {}, isOffline: false, failedMessages: [], draft: '',
      onDraftChange: () => {}, onSend: () => {}, onCancel: () => {}, onRetry: () => {}, quickAction,
    };
    const { rerender } = render(<InputArea {...props} convState={{ type: 'llm_requesting', attempt: 1 }} />);
    expect(screen.queryByRole('button', { name: 'Brief me on current work' })).not.toBeInTheDocument();

    rerender(<InputArea {...props} convState={idleState} />);
    expect(screen.getByRole('button', { name: 'Brief me on current work' })).toBeInTheDocument();
  });

  it('keeps idle send copy unchanged', () => {
    renderInput({ cwd: 'conv-idle-copy', draft: '' });

    const send = screen.getByRole('button', { name: 'Send message' });
    expect(send).toHaveAttribute('title', 'Send message (Enter)');
    expect(screen.getByRole('textbox').getAttribute('placeholder')).toMatch(/^Type a message\.\.\./);
  });

  it('uses icon-only action buttons with preserved accessible names and titles', () => {
    renderInput({
      cwd: 'conv-icons',
      convState: { type: 'llm_requesting', attempt: 1 },
      draft: 'change direction',
    });

    const stop = screen.getByRole('button', { name: 'Stop' });
    expect(stop).toHaveAttribute('title', 'Stop agent (Esc)');
    expect(stop).toContainHTML('svg');

    const steer = screen.getByRole('button', { name: 'Steer' });
    expect(steer).toHaveAttribute('title', 'Steer (applied at next step) (Enter)');
    expect(steer).toContainHTML('svg');
  });

  it.each<ConversationState>([
    { type: 'llm_requesting', attempt: 1 },
    { type: 'awaiting_llm' },
    { type: 'cancelling_tool', tool_use_id: 't', skipped_tools: [] },
  ])('does not render the quick action while the agent is working ($type)', (convState) => {
    renderInput({
      cwd: `conv-quick-${convState.type}`,
      convState,
      draft: '',
      quickAction: {
        label: 'Brief me on current work',
        compactLabel: 'Brief me',
        prompt: 'Summarize current work.',
      },
    });

    expect(screen.queryByRole('button', { name: 'Brief me on current work' })).not.toBeInTheDocument();
    expect(document.querySelector('.input-quick-action')).toBeNull();
  });

  it('keeps quick action and send controls together without adding a second composer action row', async () => {
    renderInput({
      cwd: 'conv-mobile',
      draft: 'hello',
      quickAction: {
        label: 'Brief me on current work',
        compactLabel: 'Brief me',
        prompt: 'Summarize current work.',
      },
    });

    const actionGroup = document.querySelectorAll('.input-inline-actions');
    expect(actionGroup).toHaveLength(1);
    await waitFor(() => {
      expect(document.querySelector('.input-inline-actions .input-quick-action')).not.toBeNull();
      expect(document.querySelector('.input-inline-actions .input-send-btn')).not.toBeNull();
    });
  });
});

describe('InputArea focusRequest contract', () => {
  it('does not steal focus on mount when focusRequest is null', () => {
    // External anchor to verify focus didn't move into the textarea.
    const anchor = document.createElement('button');
    anchor.textContent = 'anchor';
    document.body.appendChild(anchor);
    anchor.focus();
    expect(document.activeElement).toBe(anchor);

    renderInput({ cwd: 'conv-a', focusRequest: null });

    expect(document.activeElement).toBe(anchor);
    document.body.removeChild(anchor);
  });

  it('does not steal focus on mount when focusRequest is undefined', () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    renderInput({ cwd: 'conv-a' });

    expect(document.activeElement).toBe(anchor);
    document.body.removeChild(anchor);
  });

  it('focuses the textarea when a focus request arrives', () => {
    const acknowledge = vi.fn();
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    anchor.focus();

    const { rerender } = renderInput({ cwd: 'conv-a', focusRequest: null });
    expect(document.activeElement).toBe(anchor);

    rerender(
      <InputArea
        cwd="conv-a"
        scopeKey="conv-a"
        uploadConversationId="conv-a"
        convState={idleState}
        images={[]}
        setImages={() => {}}
        isOffline={false}
        failedMessages={[]}
        draft=""
        onDraftChange={() => {}}
        focusRequest={{ acknowledge }}
        onSend={() => {}}
        onCancel={() => {}}
        onRetry={() => {}}
      />,
    );

    expect(document.activeElement).toBe(screen.getByRole('textbox'));
    expect(acknowledge).toHaveBeenCalledOnce();
    document.body.removeChild(anchor);
  });

  it('does not acknowledge a request when focus fails', () => {
    const acknowledge = vi.fn();
    const focus = vi.spyOn(HTMLTextAreaElement.prototype, 'focus').mockImplementation(() => {});
    try {
      renderInput({ cwd: 'conv-a', focusRequest: { acknowledge } });
      expect(focus).toHaveBeenCalledOnce();
      expect(acknowledge).not.toHaveBeenCalled();
    } finally {
      focus.mockRestore();
    }
  });

  it('retains the request until the mounted composer becomes writable', () => {
    const acknowledge = vi.fn();
    const request = { acknowledge };
    function Harness() {
      const [convState, setConvState] = useState<ConversationState>({ type: 'awaiting_llm' });
      return <>
        <button onClick={() => setConvState(idleState)}>ready</button>
        <InputArea cwd="conv-a" scopeKey="conv-a" uploadConversationId="conv-a"
          convState={convState} images={[]} setImages={() => {}} isOffline={false}
          failedMessages={[]} draft="" onDraftChange={() => {}} focusRequest={request}
          onSend={() => {}} onCancel={() => {}} onRetry={() => {}} />
      </>;
    }
    render(<Harness />);
    expect(acknowledge).not.toHaveBeenCalled();
    expect(screen.getByRole('textbox')).not.toHaveFocus();
    fireEvent.click(screen.getByRole('button', { name: 'ready' }));
    expect(screen.getByRole('textbox')).toHaveFocus();
    expect(acknowledge).toHaveBeenCalledOnce();
  });

  it.each([false, true])('defers to an intervening scope on writable transition (remount: %s)', (remount) => {
    const acknowledge = vi.fn();
    const request = { acknowledge };
    function Harness() {
      const { pushScope, popScope } = useFocusScopeCommands();
      const [ready, setReady] = useState(false);
      return <>
        <button onClick={(event) => { pushScope('command-palette'); event.currentTarget.focus(); }}>open owner</button>
        <button onClick={() => popScope('command-palette')}>close owner</button>
        <button onClick={() => setReady(true)}>ready</button>
        <InputArea key={remount && ready ? 'replacement' : 'original'}
          cwd="conv-a" scopeKey="conv-a" uploadConversationId="conv-a"
          convState={ready ? idleState : { type: 'awaiting_llm' }} images={[]} setImages={() => {}} isOffline={false}
          failedMessages={[]} draft="" onDraftChange={() => {}} focusRequest={request}
          onSend={() => {}} onCancel={() => {}} onRetry={() => {}} />
      </>;
    }
    render(<FocusScopeProvider><Harness /></FocusScopeProvider>);
    expect(acknowledge).not.toHaveBeenCalled();
    const owner = screen.getByRole('button', { name: 'open owner' });
    fireEvent.click(owner);
    fireEvent.click(screen.getByRole('button', { name: 'ready' }));
    expect(owner).toHaveFocus();
    expect(acknowledge).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'close owner' }));
    expect(screen.getByRole('textbox')).toHaveFocus();
    expect(acknowledge).toHaveBeenCalledOnce();
  });

  it('accepts only the named yielding viewer scope and waits for a newer owner to release', () => {
    const acknowledge = vi.fn();
    function Harness() {
      const { pushScope, popScope } = useFocusScopeCommands();
      const [request, setRequest] = useState<ComposerFocusRequest | null>(null);
      return <>
        <button onClick={(event) => {
          pushScope('message-viewer');
          pushScope('command-palette');
          event.currentTarget.focus();
          setRequest({ yieldingScope: 'message-viewer', acknowledge });
        }}>send with newer owner</button>
        <button onClick={() => popScope('command-palette')}>release modal</button>
        <InputArea cwd="conv-a" scopeKey="conv-a" uploadConversationId="conv-a"
          convState={idleState} images={[]} setImages={() => {}} isOffline={false}
          failedMessages={[]} draft="" onDraftChange={() => {}} focusRequest={request}
          onSend={() => {}} onCancel={() => {}} onRetry={() => {}} />
      </>;
    }
    render(<FocusScopeProvider><Harness /></FocusScopeProvider>);
    const owner = screen.getByRole('button', { name: 'send with newer owner' });
    fireEvent.click(owner);
    expect(owner).toHaveFocus();
    expect(acknowledge).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'release modal' }));
    expect(screen.getByRole('textbox')).toHaveFocus();
    expect(acknowledge).toHaveBeenCalledOnce();
  });

  it('exposes an imperative focus() handle that focuses the textarea', () => {
    function Harness() {
      const ref = useRef<InputAreaHandle>(null);
      return (
        <>
          <button onClick={() => ref.current?.focus()}>do-focus</button>
          <InputArea
            ref={ref}
            cwd="conv-a"
            scopeKey="conv-a"
            uploadConversationId="conv-a"
            convState={idleState}
            images={[]}
            setImages={() => {}}
            isOffline={false}
            failedMessages={[]}
            draft=""
            onDraftChange={() => {}}
            onSend={() => {}}
            onCancel={() => {}}
            onRetry={() => {}}
          />
        </>
      );
    }

    render(<Harness />);
    const textarea = screen.getByRole('textbox');
    expect(document.activeElement).not.toBe(textarea);

    fireEvent.click(screen.getByText('do-focus'));
    expect(document.activeElement).toBe(textarea);
  });
});

describe('InputArea cancellation affordance', () => {
  it('keeps Stop and Steer independently available while working', () => {
    const onCancel = vi.fn();
    const onSend = vi.fn();
    renderInput({
      cwd: 'conv-cancel',
      convState: { type: 'llm_requesting', attempt: 1 },
      draft: 'change direction',
      onCancel,
      onSend,
    });

    const stop = screen.getByRole('button', { name: 'Stop' });
    const steer = screen.getByRole('button', { name: 'Steer' });
    expect(steer).toHaveAttribute('title', 'Steer (applied at next step) (Enter)');

    fireEvent.click(steer);
    expect(onSend).toHaveBeenCalledWith('change direction', [], []);
    expect(onCancel).not.toHaveBeenCalled();

    fireEvent.click(stop);
    expect(onCancel).toHaveBeenCalledOnce();
  });

  it('sends a steering message with Enter while working', () => {
    const onSend = vi.fn();
    renderInput({
      cwd: 'conv-steer',
      convState: { type: 'tool_executing', current_tool: { id: 't', name: 'bash', input: {} }, remaining_tools: [] },
      draft: 'try the other approach',
      onSend,
    });

    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' });
    expect(onSend).toHaveBeenCalledWith('try the other approach', [], []);
  });

  it('submits Enter but preserves Shift+Enter and IME composition', () => {
    const onSend = vi.fn();
    renderInput({ cwd: 'conv-keys', draft: 'hello', onSend });
    const textarea = screen.getByRole('textbox');

    fireEvent.keyDown(textarea, { key: 'Enter', shiftKey: true });
    fireEvent.keyDown(textarea, { key: 'Enter', isComposing: true });
    expect(onSend).not.toHaveBeenCalled();

    fireEvent.keyDown(textarea, { key: 'Enter' });
    expect(onSend).toHaveBeenCalledWith('hello', [], []);
  });

  it('replaces the composer with continuation progress', () => {
    renderInput({
      cwd: 'conv-continuation',
      convState: { type: 'awaiting_continuation', attempt: 1 },
    });

    expect(screen.getByRole('status')).toHaveTextContent('Compacting conversation...');
    expect(screen.getByText(/preserve context for a new conversation/i)).toBeInTheDocument();
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /stop|send|steer/i })).not.toBeInTheDocument();
  });

  it('keeps the embedded composer identity while continuation progress and handoff gate actions', () => {
    const onSend = vi.fn();
    const commonProps = {
      cwd: 'conv-continuation',
      scopeKey: 'conv-continuation',
      uploadConversationId: 'conv-continuation',
      images: [],
      setImages: () => {},
      files: [],
      setFiles: () => {},
      isOffline: false,
      failedMessages: [],
      draft: 'retained follow-up',
      onDraftChange: () => {},
      onSend,
      onCancel: () => {},
      onRetry: () => {},
      retainComposerDuringContinuation: true,
    };
    const { rerender } = render(<InputArea {...commonProps} convState={idleState} />);
    const textarea = screen.getByRole('textbox');
    textarea.focus();
    for (const convState of [
      { type: 'awaiting_continuation' as const, attempt: 1 },
      { type: 'context_exhausted' as const, summary: 'manual handoff' },
      { type: 'idle' as const },
    ]) {
      rerender(<InputArea {...commonProps} convState={convState} />);
      expect(screen.getByRole('textbox')).toBe(textarea);
      expect(textarea).toHaveValue('retained follow-up');
      expect(textarea).toHaveFocus();
      if (convState.type !== 'idle') {
        expect(screen.queryByRole('button', { name: 'Send message' })).toBeNull();
        fireEvent.submit(textarea.closest('form')!);
        expect(onSend).not.toHaveBeenCalled();
      }
    }
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('restores the retained draft after continuation completes', () => {
    const onSend = vi.fn();
    const commonProps = {
      cwd: 'conv-continuation',
      scopeKey: 'conv-continuation',
      uploadConversationId: 'conv-continuation',
      images: [],
      setImages: () => {},
      isOffline: false,
      failedMessages: [],
      draft: 'retained follow-up',
      onDraftChange: () => {},
      onSend,
      onCancel: () => {},
      onRetry: () => {},
    };
    const { rerender } = render(<InputArea {...commonProps} convState={idleState} />);

    expect(screen.getByRole('textbox')).toHaveValue('retained follow-up');

    rerender(
      <InputArea
        {...commonProps}
        convState={{ type: 'awaiting_continuation', attempt: 1 }}
      />,
    );
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(onSend).not.toHaveBeenCalled();

    rerender(<InputArea {...commonProps} convState={idleState} />);
    expect(screen.getByRole('textbox')).toHaveValue('retained follow-up');
  });

  it('keeps recovery drafts editable while submit remains gated', () => {
    const onDraftChange = vi.fn();
    render(
      <InputArea
        cwd="conv-recovery"
        scopeKey="conv-recovery"
        uploadConversationId="conv-recovery"
        convState={{ type: 'awaiting_recovery', message: 'refreshing credentials', recovery_kind: 'credential', resume: { type: 'conversation_turn' } }}
        images={[]}
        setImages={() => {}}
        isOffline={false}
        failedMessages={[]}
        draft="retained draft"
        onDraftChange={onDraftChange}
        onSend={vi.fn()}
        onCancel={() => {}}
        onRetry={() => {}}
      />,
    );
    const textarea = screen.getByRole('textbox');
    expect(textarea).toBeEnabled();
    fireEvent.change(textarea, { target: { value: 'retained draft!' } });
    expect(onDraftChange).toHaveBeenCalled();
    expect(screen.queryByRole('button', { name: /send|steer/i })).not.toBeInTheDocument();
  });

  it('allows ordinary overload steering but disables continuation overload input', () => {
    const props = {
      cwd: 'conv-overload',
      scopeKey: 'conv-overload',
      uploadConversationId: 'conv-overload',
      images: [],
      setImages: () => {},
      isOffline: false,
      failedMessages: [],
      draft: 'follow up',
      onDraftChange: () => {},
      onSend: vi.fn(),
      onCancel: () => {},
      onRetry: () => {},
    };
    const { rerender } = render(
      <InputArea
        {...props}
        convState={{
          type: 'server_overload_retrying',
          target: 'ordinary',
          attempt: 2,
          maxAttempts: 5,
          retryAt: null,
        }}
      />,
    );
    expect(screen.getByRole('textbox')).toBeEnabled();

    rerender(
      <InputArea
        {...props}
        convState={{
          type: 'server_overload_retrying',
          target: 'continuation',
          attempt: 2,
          maxAttempts: 5,
          retryAt: null,
        }}
      />,
    );
    expect(screen.getByRole('textbox')).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Steer' })).not.toBeInTheDocument();
  });

  it('keeps Stopping disabled while allowing a steering message during tool cancellation', () => {
    const onSend = vi.fn();
    render(
      <InputArea
        cwd="conv-cancelling"
        scopeKey="conv-cancelling"
        uploadConversationId="conv-cancelling"
        convState={{ type: 'cancelling_tool', tool_use_id: 't', skipped_tools: [] }}
        images={[]}
        setImages={() => {}}
        isOffline={false}
        failedMessages={[]}
        draft="do not send"
        onDraftChange={() => {}}
        onSend={onSend}
        onCancel={() => {}}
        onRetry={() => {}}
      />,
    );

    expect(screen.getByRole('button', { name: 'Stopping...' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Steer' })).toBeEnabled();
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' });
    expect(onSend).toHaveBeenCalledWith('do not send', [], []);
  });

  it('blocks sends while the first send is still optimistic', () => {
    const onSend = vi.fn();
    render(
      <InputArea
        cwd="conv-awaiting-llm"
        scopeKey="conv-awaiting-llm"
        uploadConversationId="conv-awaiting-llm"
        convState={{ type: 'awaiting_llm' }}
        images={[]}
        setImages={() => {}}
        isOffline={false}
        failedMessages={[]}
        draft="too soon"
        onDraftChange={() => {}}
        onSend={onSend}
        onCancel={() => {}}
        onRetry={() => {}}
      />,
    );

    expect(screen.queryByRole('button', { name: /send|steer/i })).not.toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' });
    expect(onSend).not.toHaveBeenCalled();
  });

  it.each([
    { type: 'awaiting_task_approval', title: 'Plan', priority: 'p1', plan: 'Do it' },
    { type: 'awaiting_user_response', questions: [] },
    { type: 'awaiting_recovery', message: 'Recover', recovery_kind: 'credential', resume: { type: 'conversation_turn' } },
    { type: 'context_exhausted', summary: 'Done' },
    { type: 'handed_off', successor_conv_id: 'next' },
    { type: 'terminal' },
    { type: 'provisioning' },
    { type: 'creation_failed' },
    { type: 'creation_cancelled' },
  ] satisfies ConversationState[])('hides chat submission in $type', (convState) => {
    const onSend = vi.fn();
    renderInput({ cwd: 'conv-blocked', convState, draft: 'must not send', onSend });

    expect(screen.queryByRole('button', { name: /send|steer/i })).not.toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' });
    expect(onSend).not.toHaveBeenCalled();
  });

  it('does not expose a cancellation control while awaiting continuation', () => {
    const onCancel = vi.fn();
    renderInput({
      cwd: 'conv-continuation',
      convState: { type: 'awaiting_continuation', attempt: 1 },
      onCancel,
    });

    fireEvent.keyDown(screen.getByRole('status'), { key: 'Escape' });
    expect(screen.queryByRole('button', { name: /stop/i })).not.toBeInTheDocument();
    expect(onCancel).not.toHaveBeenCalled();
  });
});

function renderBashTool(input: Record<string, unknown>) {
  const agentMessage: Message = {
    event_presentation: null,
    message_id: `agent-${JSON.stringify(input)}`,
    sequence_id: 1,
    conversation_id: 'conv-bash',
    message_type: 'agent',
    content: [
      {
        type: 'tool_use',
        id: 'tool-1',
        name: 'bash',
        input,
      },
    ],
    created_at: '2026-01-01T00:00:00Z',
  };

  render(<AgentMessage message={agentMessage} toolResults={new Map()} />);
}

describe('bash tool rendering', () => {
  it('renders modern bash handle operations from op and handle', () => {
    renderBashTool({ op: 'peek', handle: 'b-13', lines: 20 });
    expect(screen.getByText('peek b-13 · last 20 lines')).toBeInTheDocument();

    renderBashTool({ op: 'wait', handle: 'b-13', wait_seconds: 60, since: 42 });
    expect(screen.getByText('wait b-13 (up to 60s) · since 42')).toBeInTheDocument();

    renderBashTool({ op: 'kill', handle: 'b-13', signal: 'KILL' });
    expect(screen.getByText('kill b-13 (KILL)')).toBeInTheDocument();
  });

  it('renders malformed bash input as explicit JSON instead of placeholder text', () => {
    renderBashTool({ bogus: true });
    expect(screen.getByText('bash {"bogus":true}')).toBeInTheDocument();

    renderBashTool({ op: 'peek', handle: 'b-13', since: 0 });
    expect(screen.getByText('peek b-13')).toBeInTheDocument();

    renderBashTool({ op: 'kill', handle: 'b-13', signal: 'NOPE' });
    expect(screen.getByText('bash {"op":"kill","handle":"b-13","signal":"NOPE"}')).toBeInTheDocument();

    renderBashTool({ op: 'run', cmd: 'echo hi', command: 'legacy extra' });
    expect(screen.getByText('bash {"op":"run","cmd":"echo hi","command":"legacy extra"}')).toBeInTheDocument();

    expect(screen.queryByText('$ <bash>')).not.toBeInTheDocument();
  });

  it('renders legacy cmd-only bash input as a command', () => {
    renderBashTool({ cmd: 'echo legacy' });

    expect(screen.getByText('$ echo legacy')).toBeInTheDocument();
  });

  it('does not render a peek draft mutation action for running output', () => {
    const agentMessage: Message = {
      event_presentation: null,
      message_id: 'agent-1',
      sequence_id: 1,
      conversation_id: 'conv-bash',
      message_type: 'agent',
      content: [
        {
          type: 'tool_use',
          id: 'tool-1',
          name: 'bash',
          input: { op: 'run', cmd: 'sleep 100' },
        },
      ],
      created_at: '2026-01-01T00:00:00Z',
    };
    const resultMessage: Message = {
      event_presentation: null,
      message_id: 'tool-result-1',
      sequence_id: 2,
      conversation_id: 'conv-bash',
      message_type: 'tool',
      content: {
        tool_use_id: 'tool-1',
        content: JSON.stringify({ status: 'running', handle: 'b-1', lines: [] }),
      },
      created_at: '2026-01-01T00:00:01Z',
    };

    render(<AgentMessage message={agentMessage} toolResults={new Map([['tool-1', resultMessage]])} />);

    expect(screen.getByText('running')).toBeInTheDocument();
    expect(screen.getByText('b-1')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /peek/i })).not.toBeInTheDocument();
  });
});
describe('InputArea continuation upload ownership', () => {
  function UploadComposer({ scope, transcript }: { scope: string; transcript: string | undefined }) {
    const [files, setFiles] = useState<FileAttachment[]>([]);
    const [draft, setDraft] = useState('');
    return <InputArea cwd={undefined} scopeKey={scope} uploadConversationId={transcript}
      convState={idleState} images={[]} setImages={() => {}} files={files} setFiles={setFiles}
      isOffline={false} failedMessages={[]} draft={draft} onDraftChange={setDraft}
      onSend={() => {}} onCancel={() => {}} onRetry={() => {}} />;
  }

  it('never uploads with the product draft key while the transcript target is unhydrated', async () => {
    const upload = vi.spyOn(api, 'uploadAttachments').mockResolvedValue([rejectedFile]);
    const view = render(<UploadComposer scope="product:p" transcript={undefined} />);
    fireEvent.drop(document.getElementById('input-area')!, {
      dataTransfer: { types: ['Files'], files: [new File(['x'], 'notes.txt')] },
    });
    expect(upload).not.toHaveBeenCalled();
    expect(screen.getByText('Open a conversation before attaching files.')).toBeInTheDocument();
    view.rerender(<UploadComposer scope="product:p" transcript="b" />);
    fireEvent.drop(document.getElementById('input-area')!, {
      dataTransfer: { types: ['Files'], files: [new File(['x'], 'notes.txt')] },
    });
    await screen.findByText('notes.txt');
    expect(upload).toHaveBeenCalledExactlyOnceWith('b', expect.any(Array));
    upload.mockRestore();
  });

  it('retains a pending upload across continuation and routes the next upload to the successor', async () => {
    let resolve!: (files: FileAttachment[]) => void;
    const upload = vi.spyOn(api, 'uploadAttachments')
      .mockImplementationOnce(() => new Promise<FileAttachment[]>(done => { resolve = done; }))
      .mockResolvedValueOnce([{ ...rejectedFile, original_name: 'next.txt' }]);
    const view = render(<UploadComposer scope="product:p" transcript="a" />);
    fireEvent.drop(document.getElementById('input-area')!, {
      dataTransfer: { types: ['Files'], files: [new File(['x'], 'notes.txt')] },
    });
    expect(upload).toHaveBeenLastCalledWith('a', expect.any(Array));
    const textarea = screen.getByRole('textbox');
    fireEvent.change(textarea, { target: { value: 'keep this draft' } });
    textarea.focus();
    expect(screen.getByRole('button', { name: 'Send message' })).toBeDisabled();
    view.rerender(<UploadComposer scope="product:p" transcript="b" />);
    expect(screen.getByRole('textbox')).toBe(textarea);
    expect(document.activeElement).toBe(textarea);
    expect(textarea).toHaveValue('keep this draft');
    expect(screen.getByRole('button', { name: 'Send message' })).toBeDisabled();
    await act(async () => { resolve([rejectedFile]); });
    expect(screen.getByText('notes.txt')).toBeInTheDocument();
    fireEvent.drop(document.getElementById('input-area')!, {
      dataTransfer: { types: ['Files'], files: [new File(['x'], 'next.txt')] },
    });
    await screen.findByText('next.txt');
    expect(upload).toHaveBeenLastCalledWith('b', expect.any(Array));
    upload.mockRestore();
  });

  it('discards a pending upload after navigation to a different product', async () => {
    let resolve!: (files: FileAttachment[]) => void;
    const upload = vi.spyOn(api, 'uploadAttachments').mockImplementationOnce(
      () => new Promise<FileAttachment[]>(done => { resolve = done; }));
    const view = render(<UploadComposer scope="product:p" transcript="a" />);
    fireEvent.drop(document.getElementById('input-area')!, {
      dataTransfer: { types: ['Files'], files: [new File(['x'], 'notes.txt')] },
    });
    view.rerender(<UploadComposer scope="product:q" transcript="c" />);
    await act(async () => { resolve([rejectedFile]); });
    expect(screen.queryByText('notes.txt')).not.toBeInTheDocument();
    expect(screen.queryByText('Uploading attachments...')).not.toBeInTheDocument();
    upload.mockRestore();
  });
});

describe('InputArea file-tree drag-and-drop', () => {
  const FILE_TREE_DRAG_TYPE = 'application/x-phoenix-file-path';

  function renderForDnd() {
    return renderInput({ cwd: '/repo', scopeKey: 'conv-dnd' });
  }

  function makeDropEvent(types: string[], data: Record<string, string> = {}, files: File[] = []) {
    return {
      preventDefault: vi.fn(),
      dataTransfer: {
        types,
        getData: (type: string) => data[type] ?? '',
        files,
      },
    };
  }

  it('inserts ./path for text files on custom-type drop', () => {
    const handler = vi.fn();
    window.addEventListener('phoenix:insert-draft', handler);
    renderForDnd();

    const footer = document.getElementById('input-area')!;
    const dropEvent = makeDropEvent(
      [FILE_TREE_DRAG_TYPE],
      { [FILE_TREE_DRAG_TYPE]: JSON.stringify({ relativePath: 'src/main.rs', isDirectory: false }) },
    );
    fireEvent.drop(footer, dropEvent as unknown as React.DragEvent);

    expect(handler).toHaveBeenCalledWith(
      expect.objectContaining({ detail: { text: './src/main.rs ' } }),
    );
    window.removeEventListener('phoenix:insert-draft', handler);
  });

  it('inserts ./path for directories on custom-type drop', () => {
    const handler = vi.fn();
    window.addEventListener('phoenix:insert-draft', handler);
    renderForDnd();

    const footer = document.getElementById('input-area')!;
    const dropEvent = makeDropEvent(
      [FILE_TREE_DRAG_TYPE],
      { [FILE_TREE_DRAG_TYPE]: JSON.stringify({ relativePath: 'src', isDirectory: true }) },
    );
    fireEvent.drop(footer, dropEvent as unknown as React.DragEvent);

    expect(handler).toHaveBeenCalledWith(
      expect.objectContaining({ detail: { text: './src ' } }),
    );
    window.removeEventListener('phoenix:insert-draft', handler);
  });

  it('inserts ./path for non-text files on custom-type drop', () => {
    const handler = vi.fn();
    window.addEventListener('phoenix:insert-draft', handler);
    renderForDnd();

    const footer = document.getElementById('input-area')!;
    const dropEvent = makeDropEvent(
      [FILE_TREE_DRAG_TYPE],
      { [FILE_TREE_DRAG_TYPE]: JSON.stringify({ relativePath: 'assets/logo.png', isDirectory: false }) },
    );
    fireEvent.drop(footer, dropEvent as unknown as React.DragEvent);

    expect(handler).toHaveBeenCalledWith(
      expect.objectContaining({ detail: { text: './assets/logo.png ' } }),
    );
    window.removeEventListener('phoenix:insert-draft', handler);
  });

  it('inserts ./path for paths with whitespace on custom-type drop', () => {
    const handler = vi.fn();
    window.addEventListener('phoenix:insert-draft', handler);
    renderForDnd();

    const footer = document.getElementById('input-area')!;
    const dropEvent = makeDropEvent(
      [FILE_TREE_DRAG_TYPE],
      { [FILE_TREE_DRAG_TYPE]: JSON.stringify({ relativePath: 'src/test data/input.ts', isDirectory: false }) },
    );
    fireEvent.drop(footer, dropEvent as unknown as React.DragEvent);

    expect(handler).toHaveBeenCalledWith(
      expect.objectContaining({ detail: { text: './src/test data/input.ts ' } }),
    );
    window.removeEventListener('phoenix:insert-draft', handler);
  });

  it('activates drop highlight for custom-type drag', () => {
    renderForDnd();
    const footer = document.getElementById('input-area')!;

    fireEvent.dragEnter(footer, makeDropEvent([FILE_TREE_DRAG_TYPE]) as unknown as React.DragEvent);
    expect(footer.className).toContain('input-area--drag-over');
  });

  it('ignores drops without Files or custom type', () => {
    const handler = vi.fn();
    window.addEventListener('phoenix:insert-draft', handler);
    renderForDnd();

    const footer = document.getElementById('input-area')!;
    const dropEvent = makeDropEvent(['text/plain'], { 'text/plain': 'hello' });
    fireEvent.drop(footer, dropEvent as unknown as React.DragEvent);

    expect(handler).not.toHaveBeenCalled();
    window.removeEventListener('phoenix:insert-draft', handler);
  });
});
