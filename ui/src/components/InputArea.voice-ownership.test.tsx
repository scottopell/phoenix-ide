import { delayNextWrite, failNextRemoval, failNextWrite, resetJournals } from './VoiceInput/testJournal';
import { useState } from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ConnectedInputArea } from './InputArea';
import { ExpansionError, type FileAttachment } from '../api';
import { DraftStore } from '../conversation/DraftStore';
import { DraftContext } from '../conversation/DraftContext';
import { setTestViewportWidth } from '../testFixtures/viewport';
import { preference } from './VoiceInput/destination';
import { endpoint } from './VoiceInput/capture';

vi.mock('./VoiceInput/journal', async () => import('./VoiceInput/testJournal'));

const file: FileAttachment = { original_name: 'notes.txt', stored_path: '/uploads/a/notes.txt', media_type: 'text/plain', size_bytes: 42 };
const send = vi.fn<() => Promise<void>>();
const cancelAgent = vi.fn();
const mic = vi.fn();
const stop = vi.fn();
const close = vi.fn(async () => {});
const post = vi.fn<(options: RequestInit) => Promise<Response>>();
const track = { stop, onmute: null as (() => void) | null };
const stream = { getTracks: () => [track], getAudioTracks: () => [track] };
const port = {
  onmessage: null as ((event: { data: ArrayBuffer | null }) => void) | null,
  close: vi.fn(), postMessage: vi.fn(() => port.onmessage?.({ data: null })),
};
let store: DraftStore;
const turbo = 'whisper-large-v3-turbo';
const large = 'whisper-large-v3';
const cohere = 'cohere-transcribe-03-2026';
let hostModels: string[];
const uploads: string[] = [];
const picker = () => screen.getByRole('combobox', { name: 'Dictation model and location' });
function Harness({ scope = 'a' }: { scope?: string }) {
  const [files, setFiles] = useState([file]);
  return <DraftContext.Provider value={store}>
    <ConnectedInputArea slug={scope} scopeKey={scope} uploadConversationId={scope} cwd={undefined}
      convState={{ type: 'idle' }} images={[]} setImages={() => {}} files={files} setFiles={setFiles}
      isOffline={false} failedMessages={[]} onSend={send} onCancel={cancelAgent} onRetry={() => {}} />
  </DraftContext.Provider>;
}
function click(name: string) { fireEvent.click(screen.getByRole('button', { name })); }
const box = () => screen.getByRole('textbox') as HTMLTextAreaElement;
const escape = () => fireEvent.keyDown(window, { key: 'Escape' });
async function discard() {
  click('Discard');
  await screen.findByRole('alertdialog');
  click('Discard permanently');
}
async function choose() {
  fireEvent.click(await screen.findByRole('button', { name: 'Dictate message' }));
  expect(screen.queryByRole('combobox')).toBeNull();
}
async function record() {
  const priorUploads = post.mock.calls.length;
  await choose();
  await screen.findByRole('timer');
  act(() => port.onmessage!({ data: new Int16Array(320).fill(42).buffer }));
  expect(post).toHaveBeenCalledTimes(priorUploads);
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const reply = () => Response.json({ text: 'blue pencils' });
const rejection = () => new ExpansionError({ error: 'Skill failed', error_type: 'skill_invocation_failed', reference: '/broken-skill' });

describe('connected host dictation in the real composer', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetJournals();
    store = new DraftStore();
    store.dispatch('a', { type: 'set_draft', text: 'seven red pens' });
    hostModels = [turbo];
    uploads.length = 0;
    localStorage.removeItem(preference);
    send.mockReset().mockResolvedValue(undefined);
    mic.mockReset().mockResolvedValue(stream);
    post.mockReset().mockImplementation(async () => reply());
    vi.stubGlobal('fetch', vi.fn(async (url: string, options: RequestInit) => {
      if (options.method === 'POST') {
        uploads.push(url);
        if (![turbo, large, cohere].some(id => url === `${endpoint}?model=${id}`)) throw new Error('Unexpected destination');
        return post(options);
      }
      if (url !== endpoint) throw new Error('Unexpected destination');
      return Response.json({ models: hostModels });
    }));
    Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: { getUserMedia: mic } });
    vi.stubGlobal('AudioContext', class {
      sampleRate = 48000; state = 'running'; resume = async () => {}; close = close;
      audioWorklet = { addModule: async () => {} };
      createMediaStreamSource() { return { connect: (node: unknown) => node }; }
    });
    vi.stubGlobal('AudioWorkletNode', class { port = port; connect() {} disconnect() {} });
  });
  afterEach(() => {
    Reflect.deleteProperty(navigator, 'mediaDevices');
    vi.unstubAllGlobals(); vi.clearAllMocks(); vi.restoreAllMocks();
    setTestViewportWidth(1024);
  });

  it.each([375, 1440])('replaces a selection after Stop only, preserves attachments, undo and explicit Send at %i px', async width => {
    setTestViewportWidth(width);
    render(<Harness/>);
    box().focus(); box().setSelectionRange(6, 14);
    await record();
    expect(screen.getByRole('button', { name: 'Send message' })).toBeDisabled();
    fireEvent.keyDown(box(), { key: 'Enter' });
    expect(send).not.toHaveBeenCalled();
    click('Stop & transcribe');
    expect(stop).toHaveBeenCalledTimes(1);
    expect(close).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
    expect(post).toHaveBeenCalledWith(expect.objectContaining({ body: expect.objectContaining({ size: 640 }), redirect: 'error', mode: 'same-origin' }));
    await screen.findByRole('button', { name: 'Undo dictation' });
    expect(box()).toHaveValue('seven blue pencils');
    expect(box().selectionStart).toBe(18);
    expect(send).not.toHaveBeenCalled();
    click('Undo dictation');
    expect(box()).toHaveValue('seven red pens');
    expect([box().selectionStart, box().selectionEnd]).toEqual([6, 14]);
    await record(); click('Stop & transcribe');
    await screen.findByRole('button', { name: 'Undo dictation' });
    fireEvent.change(box(), { target: { value: 'edited' } });
    expect(screen.queryByText('Undo dictation')).toBeNull();
    click('Send message');
    expect(send).toHaveBeenCalledExactlyOnceWith('edited', [], [file]);
  });

  it('keeps a late local-storage failure visible without replacing the open options', async () => {
    render(<Harness/>); await record();
    const pending = deferred<void>(); delayNextWrite(pending.promise);
    escape(); click('Dictation options and saved audio');
    await act(async () => pending.reject(new Error('full')));
    expect(await screen.findByRole('alert')).toHaveTextContent('No audio was saved');
    expect(picker()).toBeVisible();
    click('Dismiss storage warning'); expect(screen.queryByRole('alert')).toBeNull();
    expect(post).not.toHaveBeenCalled(); expect(box()).toHaveValue('seven red pens');
  });

  it.each(['end', 'error'])('offers finalized browser text for review after unexpected %s', async failure => {
    class Speech {
      onresult: ((event: { results: unknown[] }) => void) | null = null;
      onend: (() => void) | null = null;
      onerror: ((event: { error: string }) => void) | null = null;
      start() {
        this.onresult?.({ results: [{ isFinal: true, 0: { transcript: 'partial result' } }] });
        if (failure === 'error') this.onerror?.({ error: 'network' });
        else this.onend?.();
      }
      stop() {}
      abort() {}
    }
    vi.stubGlobal('SpeechRecognition', Speech);
    render(<Harness/>); click('Dictation options and saved audio'); click('Browser service · Live');
    expect(screen.getByText(/partial result/)).toBeVisible(); expect(box()).toHaveValue('seven red pens');
    click('Discard'); expect(screen.getByRole('alertdialog')).toBeVisible(); click('Keep text');
    box().setSelectionRange(0, 14); click('Insert here'); expect(box()).toHaveValue('partial result');
    expect(post).not.toHaveBeenCalled(); expect(send).not.toHaveBeenCalled();
  });

  it('reports a failed final append on Escape instead of claiming the take was saved', async () => {
    render(<Harness/>); await record(); failNextWrite(); escape();
    expect(await screen.findByRole('alert')).toHaveTextContent('No audio was saved');
    expect(stop).toHaveBeenCalledOnce(); expect(post).not.toHaveBeenCalled();
    expect(box()).toHaveValue('seven red pens');
  });

  it('does not start the host while a second Mac choice is being refreshed', async () => {
    const pending = deferred<unknown>();
    const bridge = vi.fn().mockResolvedValueOnce({ models: [large], configurationID: 'earlier' }).mockReturnValue(pending.promise);
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'doc');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    await screen.findByRole('button', { name: 'Dictate message' });
    fireEvent(window, new Event('phoenix:mac-dictation-reset'));
    fireEvent(window, new Event('phoenix:mac-dictation'));
    click('Dictate message'); expect(mic).not.toHaveBeenCalled();
    await act(async () => pending.resolve({ models: [large], configurationID: 'later' }));
    expect(picker()).toHaveValue(''); expect(mic).not.toHaveBeenCalled();
  });

  it('stops the microphone before confirming, defaults to keeping audio, and never invokes Send', async () => {
    render(<Harness/>); await record();
    click('Discard');
    expect(stop).toHaveBeenCalledOnce();
    await screen.findByRole('alertdialog');
    expect(screen.getByRole('button', { name: 'Keep recording' })).toHaveFocus();
    expect(post).not.toHaveBeenCalled();
    escape(); expect(screen.getByRole('button', { name: 'Resume' })).toBeEnabled();
    click('Resume'); await screen.findByRole('timer');
    expect(mic).toHaveBeenCalledTimes(2);
    await discard();
    expect(stop).toHaveBeenCalledTimes(2);
    expect(box()).toHaveValue('seven red pens');
    expect(post).not.toHaveBeenCalled(); expect(send).not.toHaveBeenCalled();
  });

  it('does not ask to discard an empty recording or a pending permission request', async () => {
    render(<Harness/>); await choose(); await screen.findByRole('timer');
    click('Discard');
    await screen.findByRole('button', { name: 'Dictate message' });
    expect(screen.queryByRole('alertdialog')).toBeNull(); expect(post).not.toHaveBeenCalled();
  });

  it('keeps escaped audio behind the options button without intercepting the next mic tap', async () => {
    render(<Harness/>); await record(); escape();
    expect(stop).toHaveBeenCalledOnce();
    await act(async () => {});
    await record(); expect(mic).toHaveBeenCalledTimes(2);
    await discard(); click('Dictation options and saved audio');
    await screen.findByText('Transcribe saved audio'); click('Discard saved audio');
    expect(screen.getByRole('alertdialog')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Keep recording' })).toHaveFocus();
    escape(); expect(screen.getByText('Transcribe saved audio')).toBeVisible();
    expect(post).not.toHaveBeenCalled(); expect(send).not.toHaveBeenCalled();
  });

  it('starts the remembered option with a single tap even when another model is available', async () => {
    hostModels = [large, turbo]; localStorage.setItem(preference, `host:${large}`);
    render(<Harness/>); await record();
    expect(screen.getByText(/Connected host .*Whisper large-v3$/)).toBeVisible();
    click('Stop & transcribe'); await screen.findByText('Undo dictation');
    await record(); click('Stop & transcribe'); await screen.findByText('Undo dictation');
    expect(mic).toHaveBeenCalledTimes(2); expect(uploads).toEqual([`${endpoint}?model=${large}`, `${endpoint}?model=${large}`]);
    expect(send).not.toHaveBeenCalled();
  });

  it('replaces a blank field but not attachments and restores it on completed transcription', async () => {
    store.dispatch('a', { type: 'set_draft', text: '' });
    render(<Harness/>); const field = box(); await record();
    expect(field).not.toBeVisible(); expect(screen.getByText('notes.txt')).toBeVisible();
    click('Stop & transcribe'); await screen.findByText('Undo dictation');
    expect(box()).toBeVisible(); expect(box()).toHaveValue('blue pencils');
    expect(send).not.toHaveBeenCalled();
  });

  it('pauses before offering to discard a pending transcription and ignores its late reply', async () => {
    const delayed = deferred<Response>(); post.mockReturnValueOnce(delayed.promise);
    render(<Harness/>); await record(); click('Stop & transcribe'); await waitFor(() => expect(post).toHaveBeenCalledOnce());
    click('Discard'); expect(screen.getByRole('alertdialog')).toBeVisible();
    expect(post.mock.calls[0]![0].signal?.aborted).toBe(true);
    await act(async () => delayed.resolve(reply())); click('Keep recording');
    expect(box()).toHaveValue('seven red pens'); expect(screen.getByText('Retry')).toBeVisible();
    escape(); expect(send).not.toHaveBeenCalled();
  });

  it('keeps audio with Escape before another keyboard owner, without agent cancellation or upload', async () => {
    render(<Harness/>); await record();
    window.addEventListener('keydown', cancelAgent, true);
    try { fireEvent.keyDown(box(), { key: 'Escape' }); } finally { window.removeEventListener('keydown', cancelAgent, true); }
    expect(stop).toHaveBeenCalledTimes(1); expect(post).not.toHaveBeenCalled();
    expect(cancelAgent).not.toHaveBeenCalled(); expect(box()).toHaveValue('seven red pens');
  });

  it('releases a late permission grant and ignores it after a newer attempt', async () => {
    const pending = deferred<typeof stream>(); mic.mockReturnValueOnce(pending.promise);
    render(<Harness/>); await choose(); click('Cancel');
    await act(async () => pending.resolve(stream));
    expect(stop).toHaveBeenCalledTimes(1); expect(post).not.toHaveBeenCalled();
    await record(); expect(screen.getByRole('timer')).toBeVisible();
  });

  it('reports denied permission without submitting and restores normal typing', async () => {
    mic.mockRejectedValueOnce(Object.assign(new Error(), { name: 'NotAllowedError' }));
    render(<Harness/>); await choose();
    expect(await screen.findByRole('alert')).toHaveTextContent('Allow microphone');
    click('Dismiss'); expect(send).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Send message' })).toBeEnabled();
  });

  it.each(['hidden', 'mute'])('holds partial speech on %s and retries the same clip only after explicit clicks', async event => {
    post.mockResolvedValueOnce(new Response(null, { status: 503 }));
    render(<Harness/>); await record();
    if (event === 'mute') act(() => track.onmute!());
    else fireEvent(window, new Event('pagehide'));
    expect(stop).toHaveBeenCalledOnce(); expect(post).not.toHaveBeenCalled();
    await screen.findByText('Transcribe'); click('Transcribe'); await screen.findByText('Retry'); expect(post).toHaveBeenCalledOnce();
    click('Retry'); await screen.findByText('Undo dictation');
    expect(post.mock.calls[1]![0].body).toBe(post.mock.calls[0]![0].body);
  });

  it('rejects even a late successful response on another thread', async () => {
    const delayed = deferred<Response>(); post.mockReturnValueOnce(delayed.promise);
    const view = render(<Harness/>); await record(); click('Stop & transcribe');
    await waitFor(() => expect(post).toHaveBeenCalledOnce());
    view.rerender(<Harness scope="b"/>);
    expect(post.mock.calls[0]![0].signal?.aborted).toBe(true);
    await act(async () => delayed.resolve(reply()));
    expect(box()).toHaveValue(''); expect(store.getSnapshot('a').draft).toBe('seven red pens');
  });

  it('does not overwrite edits, even A → B → A; explicit insertion uses the new caret', async () => {
    render(<Harness/>); await record();
    act(() => { for (const text of ['new', 'seven red pens']) store.dispatch('a', { type: 'set_draft', text }); });
    click('Stop & transcribe'); await screen.findByText('Insert here');
    expect(box()).toHaveValue('seven red pens'); box().setSelectionRange(0, 0); click('Insert here');
    expect(box()).toHaveValue('blue pencils seven red pens');
  });

  it('keeps a rejected voice submission separate from the next recording, including after cancel', async () => {
    const pending = deferred<void>(); send.mockReturnValueOnce(pending.promise);
    render(<Harness/>); box().setSelectionRange(0, 14); await record(); click('Stop & transcribe');
    await screen.findByText('Undo dictation'); click('Send message'); await record();
    await act(async () => pending.reject(rejection()));
    expect(document.querySelector('#message-input')).toHaveValue(''); expect(store.getRejected('a')[0]?.text).toBe('blue pencils');
    fireEvent.click(screen.getByText('Unsent message'));
    expect(screen.getByRole('button', { name: 'Restore unsent message' })).toBeDisabled();
    escape(); expect(box()).toHaveValue('');
  });

  it('does not restore a late rejection over a newer silent dictation lifetime', async () => {
    const pending = deferred<void>(); send.mockReturnValueOnce(pending.promise);
    render(<Harness/>); click('Send message'); await choose(); escape();
    await act(async () => pending.reject(rejection()));
    expect(box()).toHaveValue(''); expect(store.getRejected('a')).toHaveLength(1);
  });

  it('never offers an unproved host model or chat route', async () => {
    hostModels = ['codex', 'cohere', 'chat'];
    await act(async () => { render(<Harness/>); });
    expect(screen.queryByRole('button', { name: 'Dictate message' })).toBeNull();
    expect(mic).not.toHaveBeenCalled(); expect(box()).toBeEnabled();
  });

  it('pins the selected model for retry and never substitutes for a missing previous selection', async () => {
    hostModels = [turbo, large, large, 'chat'];
    post.mockResolvedValueOnce(new Response(null, { status: 503 }));
    const mounted = render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictate message' }));
    expect(screen.getByRole('button', { name: 'Record' })).toBeDisabled();
    expect(screen.getAllByRole('option')).toHaveLength(3);
    fireEvent.change(picker(), { target: { value: `host:${large}` } });
    click('Record'); await screen.findByRole('timer');
    act(() => port.onmessage!({ data: new ArrayBuffer(640) }));
    click('Stop & transcribe'); await screen.findByText('Retry'); click('Retry'); await screen.findByText('Undo dictation');
    expect(uploads).toEqual([`${endpoint}?model=${large}`, `${endpoint}?model=${large}`]);
    mounted.unmount(); hostModels = [turbo];
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictate message' }));
    await screen.findByText(/Unavailable: .*Whisper large-v3/);
    expect(screen.getByRole('button', { name: 'Record' })).toBeDisabled();
    expect(mic).toHaveBeenCalledTimes(1);
    expect(picker()).toHaveValue('');
  });

  it('keeps the unavailable Mac preference instead of picking the same host model', async () => {
    localStorage.setItem(preference, `mac:${turbo}`);
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictate message' }));
    expect(await screen.findByText(/Unavailable: .*This Mac/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Record' })).toBeDisabled();
    expect(mic).not.toHaveBeenCalled();
  });

  it('starts browser recognition only on explicit live-service selection and never forwards a Phoenix clip', async () => {
    hostModels = [];
    const start = vi.fn(); const abort = vi.fn();
    class Stub {
      start = start; abort = abort;
      onend: (() => void) | null = null;
      onresult: ((e: { results: unknown[] }) => void) | null = null;
      stop() {
        this.onresult?.({ results: [{ isFinal: true, 0: { transcript: 'synthetic' } }] });
        this.onend?.();
      }
    }
    vi.stubGlobal('AudioWorkletNode', undefined);
    vi.stubGlobal('SpeechRecognition', Stub);
    render(<Harness/>); box().setSelectionRange(0, 14);
    for (let i = 0; i < 2; i++) {
      click('Dictate message');
      expect(start).toHaveBeenCalledTimes(i);
      click('Browser service · Live');
      expect(box()).toHaveValue('seven red pens');
      if (i === 0) fireEvent.keyDown(box(), { key: 'Escape' });
      else click('Stop browser speech');
    }
    expect(box()).toHaveValue('synthetic');
    expect(abort).toHaveBeenCalledOnce(); expect(mic).not.toHaveBeenCalled();
    expect(post).not.toHaveBeenCalled(); expect(send).not.toHaveBeenCalled();
  });

  it('discards a cancelled POST and ignores late results after a new recording', async () => {
    const pending = deferred<Response>(); post.mockReturnValueOnce(pending.promise);
    render(<Harness/>); await record(); click('Stop & transcribe'); await waitFor(() => expect(post).toHaveBeenCalledOnce()); escape(); await record();
    await act(async () => pending.resolve(reply()));
    await waitFor(() => expect(screen.getByRole('timer')).toBeVisible());
    expect(box()).toHaveValue('seven red pens');
  });

  it('warms the chosen host without audio, shares one take across all segments and explicitly ends it', async () => {
    const calls: RequestInit[] = [];
    const model = 'whisper-large-v3-turbo-gguf';
    vi.stubGlobal('fetch', vi.fn(async (url: string, options: RequestInit) => {
      if (options.method !== 'POST') return Response.json({ models: [model], reusable: [model] });
      expect(url).toBe(`${endpoint}?model=${model}`);
      calls.push(options);
      return Response.json({ text: 'confirmed' });
    }));
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictation options and saved audio' }));
    expect(calls).toHaveLength(0);
    click('Record'); await screen.findByRole('timer');
    for (let i = 0; i < 26; i++) await act(async () => port.onmessage!({ data: new ArrayBuffer(32000) }));
    expect(calls).toHaveLength(1);
    expect(calls[0]!.body).toBeUndefined();
    click('Stop & transcribe'); await screen.findByText('Undo dictation');
    const headers = calls.map(options => new Headers(options.headers));
    expect(headers.map(h => h.get('X-Phoenix-Dictation-Action'))).toEqual(['prepare', null, null, 'end']);
    const ids = headers.map(h => h.get('X-Phoenix-Dictation-Take'));
    expect(ids[0]).toBeTruthy(); expect(new Set(ids).size).toBe(1);
    expect(calls[3]!.body).toBeUndefined();
    expect(send).not.toHaveBeenCalled();
  });

  it('prepares only the native worker and retires it on Escape without ever posting', async () => {
    hostModels = [];
    const messages: { kind: string; take?: string; pcm?: string }[] = [];
    const bridge = async (message: {kind: string; take?: string; pcm?: string}) => {
      messages.push(message);
      if (message.kind === 'available') return { models: [cohere], reusable: [cohere], configurationID: 'active' };
      return true;
    };
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'doc');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictation options and saved audio' }));
    click('Record'); await screen.findByRole('timer'); escape();
    await waitFor(() => expect(messages.map(m => m.kind)).toEqual(['available', 'prepare', 'end']));
    expect(messages[1]!.take).toBeTruthy(); expect(messages[1]!.take).toBe(messages[2]!.take);
    expect(messages.every(m => !m.pcm)).toBe(true);
    expect(post).not.toHaveBeenCalled();
  });

  it('releases the journal after cancelling a Mac whose warmup never replies', async () => {
    hostModels = [];
    const messages: string[] = [];
    const bridge = async (msg: { kind: string }) => {
      messages.push(msg.kind);
      if (msg.kind === 'available') return { models: [cohere], reusable: [cohere], configurationID: 'verified' };
      if (msg.kind === 'prepare') return new Promise(() => {});
      return true;
    };
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'doc');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictation options and saved audio' }));
    click('Record'); await screen.findByRole('timer');
    for (let i = 0; i < 6; i++) await act(async () => port.onmessage!({ data: new Int16Array(16000).fill(222).buffer }));
    failNextRemoval(); await discard();
    expect(await screen.findByRole('alert')).toHaveTextContent('could not be deleted');
    expect(messages).toContain('end'); expect(messages).not.toContain('transcribe');
    expect(post).not.toHaveBeenCalled();
  });

  it('does not let a delayed pause retirement kill the next worker lifetime', async () => {
    const calls: Headers[] = [];
    const delayedEnd = deferred<Response>();
    vi.stubGlobal('fetch', vi.fn(async (_url: string, options: RequestInit) => {
      if (options.method !== 'POST') return Response.json({ models: [cohere], reusable: [cohere] });
      calls.push(new Headers(options.headers));
      if (calls.length === 2) return delayedEnd.promise;
      return Response.json({ text: 'done' });
    }));
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictation options and saved audio' }));
    click('Record'); await screen.findByRole('timer');
    act(() => port.onmessage!({ data: new ArrayBuffer(320) }));
    click('Pause'); await screen.findByText('Resume'); click('Resume'); await screen.findByRole('timer');
    await act(async () => delayedEnd.resolve(Response.json({})));
    click('Stop & transcribe'); await screen.findByText('Undo dictation');
    const ids = calls.map(c => c.get('X-Phoenix-Dictation-Take'));
    expect(calls.map(c => c.get('X-Phoenix-Dictation-Action'))).toEqual(['prepare', 'end', 'prepare', null, 'end']);
    expect(ids[0]).toBeTruthy(); expect(ids[2]).not.toBe(ids[0]);
    expect(ids).toEqual([ids[0], ids[0], ids[2], ids[2], ids[2]]);
  });

  it('uses a new native worker ID when a warmup times out before Stop', async () => {
    hostModels = [];
    const messages: { kind: string; take?: string }[] = [];
    const bridge = async (msg: {kind: string; take?: string}) => {
      messages.push(msg);
      if (msg.kind === 'available') return { models: [cohere], reusable: [cohere], configurationID: 'warm' };
      if (msg.kind === 'prepare') return new Promise(() => {});
      return msg.kind === 'transcribe' ? 'final' : true;
    };
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'doc');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictation options and saved audio' }));
    vi.useFakeTimers();
    try {
      await act(async () => click('Record'));
      act(() => port.onmessage!({ data: new ArrayBuffer(320) }));
      await act(async () => vi.advanceTimersByTimeAsync(10_001));
    } finally { vi.useRealTimers(); }
    click('Stop & transcribe'); await screen.findByText('Undo dictation');
    expect(messages.map(m => m.kind)).toEqual(['available', 'prepare', 'end', 'transcribe', 'end']);
    expect(messages[2]!.take).toBe(messages[1]!.take);
    expect(messages[3]!.take).not.toBe(messages[1]!.take);
    expect(messages[4]!.take).toBe(messages[3]!.take);
    expect(post).not.toHaveBeenCalled();
  });

  it('ends a reusable worker when finalization fails without discarding the take', async () => {
    const calls: RequestInit[] = [];
    vi.stubGlobal('fetch', vi.fn(async (_url: string, options: RequestInit) => {
      if (options.method !== 'POST') return Response.json({ models: [cohere], reusable: [cohere] });
      calls.push(options);
      return options.body ? new Response(null, { status: 422 }) : Response.json({});
    }));
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictation options and saved audio' }));
    click('Record'); await screen.findByRole('timer');
    act(() => port.onmessage!({ data: new Int16Array(320).fill(450).buffer }));
    click('Stop & transcribe'); await screen.findByText('Retry');
    expect(calls.map(c => new Headers(c.headers).get('X-Phoenix-Dictation-Action'))).toEqual(['prepare', null, 'end']);
    expect(box()).toHaveValue('seven red pens');
    click('Keep'); await act(async () => {}); click('Dictation options and saved audio');
    expect(await screen.findByText('Transcribe saved audio')).toBeVisible();
  });

  it.each(['host', 'mac'])('routes Cohere only to the chosen %s, including preview', async location => {
    hostModels = [cohere];
    let passes = 0;
    const bridge = vi.fn(async (msg: { kind: string }) => msg.kind === 'available'
      ? { models: [cohere], configurationID: 'confirmed' } : ++passes === 1 ? 'provisional words' : 'blue pencils');
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'doc');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictate message' }));
    expect(await screen.findByRole('option', { name: /This Mac .* Cohere Transcribe/ })).toBeInTheDocument();
    fireEvent.change(picker(), { target: { value: `${location}:${cohere}` } });
    click('Record'); await screen.findByRole('timer');
    for (let i = 0; i < 6; i++) await act(async () => port.onmessage!({ data: new Int16Array(16000).fill(240).buffer }));
    if (location === 'mac') await screen.findByText('Preview: provisional words');
    expect(box()).toHaveValue('seven red pens');
    expect(post).not.toHaveBeenCalled();
    click('Stop & transcribe'); await screen.findByText('Undo dictation');
    if (location === 'mac') {
      expect(passes).toBe(2);
      expect(box().value).toContain('blue pencils');
      expect(box().value).not.toContain('provisional words');
      expect(bridge).toHaveBeenLastCalledWith(expect.objectContaining({ model: cohere, configurationID: 'confirmed' }));
      expect(post).not.toHaveBeenCalled();
    } else {
      expect(uploads).toEqual([`${endpoint}?model=${cohere}`]);
      expect(bridge.mock.calls.filter(([msg]) => msg.kind !== 'available')).toHaveLength(0);
    }
    expect(send).not.toHaveBeenCalled();
  });

  it.each(['host', 'mac'])('bounds long Cohere ranges on %s and retries only the unfinished range', async location => {
    hostModels = location === 'host' ? [cohere] : [];
    const sizes: number[] = [];
    const answer = (size: number) => {
      sizes.push(size);
      if (sizes.length === 2) throw new Error('temporary model failure');
      return `word${sizes.length}`;
    };
    if (location === 'mac') {
      const bridge = async (msg: { kind: string; pcm: string }) => msg.kind === 'available'
        ? { models: [cohere], configurationID: 'confirmed' } : answer(atob(msg.pcm).length);
      vi.stubGlobal('__phoenixMacDeploymentGeneration', 'doc');
      vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    }
    post.mockImplementation(async options => Response.json({ text: answer((options.body as Blob).size) }));
    render(<Harness/>); box().setSelectionRange(0, 14);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictation options and saved audio' }));
    await screen.findByRole('option', { name: /Cohere Transcribe/ });
    click('Record'); await screen.findByRole('timer');
    for (let i = 0; i < 44; i++) await act(async () => port.onmessage!({ data: new ArrayBuffer(32000) }));
    if (location === 'mac') await waitFor(() => expect(sizes.length).toBe(1));
    expect(post).not.toHaveBeenCalled();
    click('Stop & transcribe'); await screen.findByText('Retry');
    expect(box()).toHaveValue('seven red pens');
    click('Retry'); await screen.findByText('Undo dictation');
    expect(sizes).toHaveLength(3);
    expect(sizes.every(n => n > 0 && n <= 800_000)).toBe(true);
    expect(sizes[0]! + sizes[1]!).toBe(44 * 32000);
    expect(sizes[2]).toBe(sizes[1]);
    expect(box()).toHaveValue('word1 word3');
    if (location === 'mac') expect(post).not.toHaveBeenCalled();
    expect(send).not.toHaveBeenCalled();
  });

  it('uses the selected Mac on a CPU workspace and never sends a clip to that workspace', async () => {
    hostModels = [];
    const bridge = vi.fn(async (msg: { kind: string }) => msg.kind === 'available' ? { models: [turbo], configurationID: 'selected' } : 'seven blue pencils');
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'test-document');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    box().setSelectionRange(0, 14);
    await record();
    expect(bridge).toHaveBeenCalledTimes(1);
    click('Stop & transcribe');
    await screen.findByText('Undo dictation');
    expect(bridge).toHaveBeenLastCalledWith(expect.objectContaining({ kind: 'transcribe', generation: 'test-document', model: turbo, configurationID: 'selected', pcm: expect.any(String) }));
    expect(post).not.toHaveBeenCalled();
    expect(box()).toHaveValue('seven blue pencils');
  });

  it.each(['requesting', 'recording', 'retained'])('retires %s Mac clips on native replacement without sending', async state => {
    hostModels = [];
    const permission = deferred<typeof stream>();
    if (state === 'requesting') mic.mockReturnValueOnce(permission.promise);
    const bridge = vi.fn(async () => ({ models: [turbo], configurationID: 'initial' }));
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'test-document');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    if (state === 'requesting') await choose(); else await record();
    if (state === 'retained') fireEvent(window, new Event('pagehide'));
    fireEvent(window, new Event('phoenix:mac-dictation-reset'));
    if (state === 'requesting') await act(async () => permission.resolve(stream));
    expect(stop).toHaveBeenCalledOnce();
    expect(screen.queryByText('Transcribe')).toBeNull();
    expect(screen.queryByRole('timer')).toBeNull();
    expect(bridge).toHaveBeenCalledOnce();
    expect(post).not.toHaveBeenCalled();
    expect(box()).toHaveValue('seven red pens');
  });

  it('keeps the connected-host recorder alive across Mac settings changes', async () => {
    render(<Harness/>); await record();
    fireEvent(window, new Event('phoenix:mac-dictation-reset'));
    expect(stop).not.toHaveBeenCalled();
    expect(screen.getByRole('timer')).toBeVisible();
    escape();
  });

  it('does not switch a failed Mac attempt to an available server on retry', async () => {
    const bridge = vi.fn(async (msg: { kind: string }) => {
      if (msg.kind === 'available') return { models: [turbo] };
      throw new Error('unavailable');
    });
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'test-document');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictate message' }));
    fireEvent.change(picker(), { target: { value: `mac:${turbo}` } }); click('Record');
    await screen.findByRole('timer');
    act(() => port.onmessage!({ data: new Int16Array(320).fill(42).buffer }));
    click('Stop & transcribe'); await screen.findByText('Retry'); click('Retry'); await screen.findByText('Retry');
    expect(bridge.mock.calls.filter(([msg]) => msg.kind === 'transcribe')).toHaveLength(2);
    expect(post).not.toHaveBeenCalled();
  });

  it('runs past a minute, keeps the clip after interruption and only sends on explicit transcription', async () => {
    render(<Harness/>); await record();
    for (let i = 0; i < 62; i++) {
      await act(async () => port.onmessage!({ data: new ArrayBuffer(32_000) }));
    }
    expect(stop).not.toHaveBeenCalled();
    expect(post).not.toHaveBeenCalled();
    fireEvent(window, new Event('pagehide'));
    await screen.findByText('Transcribe');
    expect(stop).toHaveBeenCalledOnce();
    expect(post).not.toHaveBeenCalled();
    click('Transcribe');
    await screen.findByText('Undo dictation');
    expect(post.mock.calls.length).toBeGreaterThan(1);
    expect(post.mock.calls.reduce((bytes, [options]) => bytes + (options.body as Blob).size, 0)).toBe(62 * 32000 + 640);
  });

  it('shows local interim text without editing, never sends audio to the connected host and re-decodes the tail', async () => {
    hostModels = [];
    let calls = 0;
    const bridge = vi.fn(async (msg: { kind: string }) => {
      if (msg.kind === 'available') return { models: [turbo], configurationID: 'local' };
      return ++calls === 1 ? 'provisional words' : 'final words';
    });
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'document');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>);
    box().setSelectionRange(0, 14); await record();
    for (let i = 0; i < 6; i++) await act(async () => port.onmessage!({ data: new Int16Array(16000).fill(250).buffer }));
    await screen.findByText('Preview: provisional words');
    expect(box()).toHaveValue('seven red pens');
    click('Stop & transcribe'); await screen.findByText('Undo dictation');
    expect(box()).toHaveValue('final words');
    expect(post).not.toHaveBeenCalled(); expect(send).not.toHaveBeenCalled();
  });

  it('recovers a stopped take only in its original scope and requires explicit insertion', async () => {
    const view = render(<Harness/>); await record();
    fireEvent(window, new Event('pagehide'));
    await screen.findByText('Keep'); click('Keep');
    await act(async () => {});
    view.rerender(<Harness scope="other"/>);
    click('Dictation options and saved audio'); expect(screen.queryByText('Transcribe saved audio')).toBeNull(); click('Close dictation options');
    view.rerender(<Harness/>); click('Dictation options and saved audio');
    await screen.findByText('Transcribe saved audio');
    expect(post).not.toHaveBeenCalled();
    click('Transcribe saved audio'); await screen.findByText('Insert here');
    expect(box()).toHaveValue('seven red pens'); box().setSelectionRange(6, 14); click('Insert here');
    expect(box()).toHaveValue('seven blue pencils'); expect(send).not.toHaveBeenCalled();
  });

  it('retains a committed prefix and retries only the failed range after a network interruption', async () => {
    post.mockResolvedValueOnce(Response.json({ text: 'first' })).mockRejectedValueOnce(new Error('offline'))
      .mockResolvedValueOnce(Response.json({ text: 'second' })).mockResolvedValueOnce(Response.json({ text: 'third' }));
    render(<Harness/>); box().setSelectionRange(0, 14); await record();
    for (let i = 0; i < 61; i++) await act(async () => port.onmessage!({ data: new ArrayBuffer(32000) }));
    click('Stop & transcribe'); await screen.findByText('Retry'); expect(box()).toHaveValue('seven red pens');
    expect(post).toHaveBeenCalledTimes(2); click('Retry'); await screen.findByText('Undo dictation');
    expect(box()).toHaveValue('first second third');
    expect(post.mock.calls[1]![0].body).toBe(post.mock.calls[2]![0].body);
    expect(post).toHaveBeenCalledTimes(4);
  });

  it('resumes a paused capture with no upload until Stop, retaining both partial blocks', async () => {
    render(<Harness/>); await record();
    click('Pause'); await screen.findByText('Resume'); expect(post).not.toHaveBeenCalled();
    click('Resume'); await screen.findByRole('timer');
    act(() => port.onmessage!({ data: new ArrayBuffer(428) }));
    click('Stop & transcribe'); await screen.findByText('Undo dictation');
    expect((post.mock.calls[0]![0].body as Blob).size).toBe(640 + 428);
    expect(stop).toHaveBeenCalledTimes(2);
  });

  it('drains the last partial packet when the page hides during Stop', async () => {
    port.postMessage.mockImplementationOnce(() => {});
    render(<Harness/>); await record(); click('Stop & transcribe');
    expect(stop).toHaveBeenCalledOnce();
    fireEvent(window, new Event('pagehide'));
    act(() => { port.onmessage!({ data: new ArrayBuffer(62) }); port.onmessage!({ data: null }); });
    await screen.findByText('Transcribe'); expect(post).not.toHaveBeenCalled();
    click('Transcribe'); await screen.findByText('Undo dictation');
    expect((post.mock.calls[0]![0].body as Blob).size).toBe(702);
  });

  it('requires review of an explicit gap instead of losing all later speech on a non-silent 422', async () => {
    post.mockResolvedValueOnce(new Response(null, { status: 422 }));
    render(<Harness/>); await record();
    for (let i = 0; i < 26; i++) await act(async () => port.onmessage!({ data: new ArrayBuffer(32000) }));
    click('Stop & transcribe'); await screen.findByText('Mark gap and continue');
    expect(post).toHaveBeenCalledOnce(); click('Mark gap and continue');
    await screen.findByText('Insert here'); expect(post).toHaveBeenCalledTimes(2);
    expect(box()).toHaveValue('seven red pens');
    expect(screen.getByText(/Review audio 0–20s/)).toHaveTextContent('blue pencils');
  });

  it('reports a failed confirmed deletion and allows a new discard attempt without an upload', async () => {
    render(<Harness/>); await record();
    await act(async () => port.onmessage!({ data: new ArrayBuffer(32000) }));
    failNextRemoval(); await discard();
    expect(await screen.findByRole('alert')).toHaveTextContent('could not be deleted');
    click('Dictation options and saved audio'); click('Discard saved audio'); click('Discard permanently');
    await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
    expect(post).not.toHaveBeenCalled();
    expect(box()).toHaveValue('seven red pens');
  });

  it.each(['Discard', 'Escape'])('clears only the recovered take after a second delete via %s', async action => {
    render(<Harness/>); await record();
    await act(async () => port.onmessage!({ data: new ArrayBuffer(32000) }));
    failNextRemoval(); await discard();
    expect(await screen.findByRole('alert')).toHaveTextContent('could not be deleted');
    // Cancelling a different recording must not acknowledge the earlier failure.
    click('Dictate message'); await screen.findByRole('timer');
    await act(async () => escape());
    expect(screen.getByRole('alert')).toHaveTextContent('could not be deleted');
    click('Dictation options and saved audio'); click('Transcribe saved audio');
    await screen.findByText('Insert here');
    click('Discard');
    if (action === 'Escape') { escape(); expect(screen.getByText('Insert here')).toBeVisible(); click('Discard'); }
    click('Discard permanently');
    await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
    expect(box()).toHaveValue('seven red pens');
    click('Dictation options and saved audio'); await act(async () => {});
    expect(screen.queryByText('Discard saved audio')).toBeNull();
    expect(screen.queryByText('Transcribe saved audio')).toBeNull();
    expect(post).toHaveBeenCalledOnce(); expect(send).not.toHaveBeenCalled();
  });

  it('clears the failed delete warning after inserting the recovered recording', async () => {
    render(<Harness/>); await record();
    await act(async () => port.onmessage!({ data: new ArrayBuffer(32000) }));
    failNextRemoval(); await discard();
    expect(await screen.findByRole('alert')).toHaveTextContent('could not be deleted');
    click('Dictation options and saved audio'); click('Transcribe saved audio');
    await screen.findByText('Insert here'); click('Insert here');
    await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
    expect(box().value).toContain('blue pencils');
    click('Dictation options and saved audio');
    await act(async () => {});
    expect(screen.queryByText('Discard saved audio')).toBeNull();
    expect(screen.queryByText('Transcribe saved audio')).toBeNull();
    expect(post).toHaveBeenCalledOnce();
  });

  it('resumes capture after aborting an in-flight local segment and reuses its bytes on Stop', async () => {
    hostModels = [];
    const pending = deferred<string>();
    const submitted: string[] = [];
    const bridge = async (msg: {kind: string; pcm: string}) => {
      if (msg.kind === 'available') return { models: [turbo], configurationID: 'same' };
      if (msg.kind === 'cancel') { pending.reject(new Error('cancelled')); return true; }
      submitted.push(msg.pcm);
      return submitted.length === 1 ? pending.promise : 'completed';
    };
    vi.stubGlobal('__phoenixMacDeploymentGeneration', 'doc');
    vi.stubGlobal('webkit', { messageHandlers: { phoenixDictation: { postMessage: bridge } } });
    render(<Harness/>); await record();
    for (let i = 0; i < 25; i++) await act(async () => port.onmessage!({ data: new ArrayBuffer(32000) }));
    await waitFor(() => expect(submitted).toHaveLength(1));
    click('Pause'); await screen.findByText('Resume'); click('Resume'); await screen.findByRole('timer');
    act(() => port.onmessage!({ data: new ArrayBuffer(400) })); click('Stop & transcribe');
    await screen.findByText('Undo dictation');
    expect(submitted[1]).toBe(submitted[0]); expect(submitted).toHaveLength(3);
    expect(post).not.toHaveBeenCalled();
  });

  it('requires an explicit choice, uses only non-submit buttons, and leaves the caret alone on cancel', async () => {
    render(<Harness/>);
    box().focus(); box().setSelectionRange(2, 7);
    fireEvent.click(await screen.findByRole('button', { name: 'Dictation options and saved audio' }));
    expect(mic).not.toHaveBeenCalled();
    for (const name of ['Record', 'Close dictation options']) expect(screen.getByRole('button', { name })).toHaveAttribute('type', 'button');
    click('Close dictation options');
    expect([box().selectionStart, box().selectionEnd]).toEqual([2, 7]);
    expect(box()).toHaveFocus();
    expect(send).not.toHaveBeenCalled();
  });

  it('restores rejected final text as an editable draft without restoring the mic', async () => {
    send.mockRejectedValueOnce(rejection());
    render(<Harness/>); box().setSelectionRange(0, 14);
    await record(); click('Stop & transcribe'); await screen.findByText('Undo dictation');
    click('Send message');
    await waitFor(() => expect(box()).toHaveValue('blue pencils'));
    expect(screen.queryByRole('timer')).toBeNull();
    expect(mic).toHaveBeenCalledTimes(1);
    expect(send).toHaveBeenCalledTimes(1);
  });

});
