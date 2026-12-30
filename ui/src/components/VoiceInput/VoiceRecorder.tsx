import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Mic, Square, Undo2 } from 'lucide-react';
import { claimTopmostEscape } from '../../hooks/topmostEscape';
import { Capture, supported } from './capture';
import { type Destination, type Model, available, previousRoute, preference, routeKey, routeLabel, macAvailable } from './destination';
import { browserRecognizer, LegacySpeech } from './legacy';
import { Meter, Progress } from './Meter';
import { Recording } from './recording';
import { SavedTake } from './SavedTake';
import { recoverable, type Take } from './journal';
import './VoiceInput.css';

type Editor = {
  scope: string | undefined;
  recoveryScope?: string;
  enabled: boolean;
  value: string;
  field: () => HTMLTextAreaElement | null;
  change: (text: string) => void;
  revision?: () => unknown;
  ownership?: (active: boolean) => void;
};

type Selection = { before: string; start: number; end: number; revision: unknown };
type Target = { selection: Selection | null; destination: Destination; recording: Recording };
type Phase =
  | { kind: 'choose'; selected?: Destination | undefined }
  | { kind: 'legacy'; session: LegacySpeech }
  | { kind: 'requesting' | 'listening'; capture: Capture; target: Target }
  | { kind: 'flushing'; target: Target; drain: Promise<void>; interrupted: boolean }
  | { kind: 'processing'; target: Target }
  | { kind: 'discarding' }
  | { kind: 'retained'; target: Target; message: string; retry: boolean }
  | { kind: 'conflict'; text: string; target?: Target; reason?: string }
  | { kind: 'error'; message: string };

function snapshot(editor: Editor): Selection {
  const field = editor.field();
  const before = editor.value;
  return { before, start: field?.selectionStart ?? before.length, end: field?.selectionEnd ?? before.length, revision: editor.revision?.() };
}

function release(phase: Phase | null, discard: boolean, failed: () => void) {
  if (phase?.kind === 'legacy') phase.session.cancel();
  if (phase && 'target' in phase && phase.target) {
    const { recording } = phase.target;
    if ('capture' in phase || phase.kind === 'flushing') {
      const drain = phase.kind === 'flushing' ? phase.drain : phase.capture.release();
      if (!discard) {
        void drain.then(() => recording.close(false)).catch(() => {});
        return;
      }
    }
    void recording.close(discard).catch(failed);
  }
}

export function useDictation(editor: Editor) {
  const latest = useRef(editor);
  const current = useRef<Phase | null>(null);
  const [phase, render] = useState<Phase | null>(null);
  const [hostModels, setHostModels] = useState<Model[]>([]);
  const [macRoutes, setMacRoutes] = useState<Destination[]>([]);
  const [previous, setPrevious] = useState(previousRoute);
  const [undo, setUndo] = useState<{ original: Selection; after: string; revision: unknown } | null>(null);
  const pendingSelection = useRef<{ value: string; start: number; end: number } | null>(null);
  const { enabled, scope } = editor;
  const recoveryScope = editor.recoveryScope ?? `thread:${scope ?? ''}`;
  const [saved, setSaved] = useState<Take[]>([]);
  const [refresh, setRefresh] = useState(0);
  const [failedRemoval, setFailedRemoval] = useState<Take | null>(null);
  function removalFailed(take: Take) {
    setFailedRemoval(take);
    setRefresh(n => n + 1);
  }
  useEffect(() => {
    if (!enabled) return;
    let live = true;
    void recoverable(recoveryScope).then(takes => { if (live) setSaved(takes); }).catch(() => {});
    return () => { live = false; };
  }, [enabled, recoveryScope, refresh]);
  const barRef = useRef<HTMLDivElement>(null);
  const keyboardControl = useRef(false);
  useLayoutEffect(() => {
    if (!keyboardControl.current) return;
    if (!phase) {
      keyboardControl.current = false;
      if (document.activeElement === document.body) latest.current.field()?.focus({ preventScroll: true });
    } else if (document.activeElement === document.body) {
      barRef.current?.querySelector<HTMLButtonElement>('.dictation-primary, .dictation-choices button, button:last-child')?.focus({ preventScroll: true });
      if (document.activeElement === document.body) barRef.current?.querySelector('button')?.focus({ preventScroll: true });
    }
  }, [phase]);

  useLayoutEffect(() => {
    latest.current = editor;
    const pending = pendingSelection.current;
    if (pending) {
      pendingSelection.current = null;
      if (pending.value === editor.value) editor.field()?.setSelectionRange(pending.start, pending.end);
    }
    if (undo && (undo.after !== editor.value || undo.revision !== editor.revision?.())) setUndo(null);
  }, [editor, undo]);

  function show(next: Phase | null) {
    const previous = current.current;
    current.current = next;
    if (!!previous !== !!next) latest.current.ownership?.(!!next);
    render(next);
  }

  function cancel() {
    const previous = current.current;
    show(null);
    release(previous, true, () => {
      if (previous && 'target' in previous && previous.target) removalFailed(previous.target.recording.take);
    });
    if (previous && 'target' in previous && previous.target) {
      setSaved(records => records.filter(item => item.id !== previous.target?.recording.take.id));
    }
  }

  useLayoutEffect(() => {
    render(null);
    setUndo(null);
    return () => {
      keyboardControl.current = false;
      const old = current.current;
      current.current = null;
      if (old) latest.current.ownership?.(false);
      release(old, false, () => {});
    };
  }, [scope, enabled]);

  useEffect(() => {
    if (!supported()) return;
    const controller = new AbortController();
    const check = () => {
      void available(controller.signal).then(ok => {
        if (!controller.signal.aborted) setHostModels(ok);
      }).catch(() => { if (!controller.signal.aborted) setHostModels([]); });
    };
    let generation = 0;
    const checkMac = () => {
      const own = ++generation;
      void macAvailable().catch(() => []).then(ok => {
        if (!controller.signal.aborted && own === generation) setMacRoutes(ok);
      });
    };
    const resetMac = () => {
      generation++;
      setMacRoutes([]);
      const live = current.current;
      if (!live) return;
      const destination = 'target' in live ? live.target?.destination : null;
      if (destination?.location === 'mac') {
        actions.current.keep();
      }
    };
    check();
    checkMac();
    window.addEventListener('phoenix:mac-dictation-reset', resetMac);
    window.addEventListener('phoenix:mac-dictation', checkMac);
    window.addEventListener('online', check);
    window.addEventListener('pageshow', check);
    return () => {
      controller.abort();
      window.removeEventListener('phoenix:mac-dictation-reset', resetMac);
      window.removeEventListener('phoenix:mac-dictation', checkMac);
      window.removeEventListener('online', check);
      window.removeEventListener('pageshow', check);
    };
  }, []);

  function insert(selection: Selection, text: string) {
    const { before, start, end } = selection;
    const left = before.slice(0, start);
    const right = before.slice(end);
    if (/[.!?]$/.test(text) && right.startsWith(text.slice(-1))) text = text.slice(0, -1);
    const prefix = /[\p{L}\p{N}]$/u.test(left) && /^[\p{L}\p{N}]/u.test(text) ? ' ' : '';
    const suffix = /^[\p{L}\p{N}]/u.test(right) && /[\p{L}\p{N}]$/u.test(text) ? ' ' : '';
    const after = left + prefix + text + suffix + right;
    const caret = after.length - right.length;
    pendingSelection.current = { value: after, start: caret, end: caret };
    show(null);
    latest.current.change(after);
    setUndo({ original: selection, after, revision: latest.current.revision?.() });
  }

  function keep() {
    const previous = current.current;
    show(null);
    if (!previous || !('target' in previous) || !previous.target) return;
    const { recording } = previous.target;
    const drain = 'capture' in previous ? previous.capture.release() : previous.kind === 'flushing' ? previous.drain : Promise.resolve();
    void drain.then(() => recording.close(false)).then(() => setRefresh(n => n + 1)).catch(() => {});
  }

  function accept(text: string, target: Target, selection: Selection) {
    insert(selection, text);
    setSaved(records => records.filter(item => item.id !== target.recording.take.id));
    const take = target.recording.take;
    void target.recording.close(true).then(() => {
      setFailedRemoval(old => old?.id === take.id ? null : old);
      setRefresh(n => n + 1);
    }).catch(() => removalFailed(take));
  }

  async function transcribe(target: Target, markGap = false) {
    const { recording, selection } = target;
    const attempt: Phase = { kind: 'processing', target };
    show(attempt);
    try {
      if (!await recording.opened()) {
        if (current.current !== attempt) return;
        void recording.close(false).catch(() => {});
        show({ kind: 'error', message: 'Recording is open elsewhere or unavailable. Close the other tab and try again.' });
        setRefresh(n => n + 1);
        return;
      }
      if (current.current !== attempt) return;
      const text = await recording.finish(markGap);
      if (current.current !== attempt) return;
      if (!text) {
        show({ kind: 'retained', target, message: 'No speech detected.', retry: true });
        return;
      }
      const editor = latest.current;
      const reason = recording.storageFailure ? 'Only the saved portion is available.'
        : recording.uncertain ? 'Review the transcript for gaps or split words.'
        : !selection ? 'Recovered recording.' : 'Draft changed.';
      if (!selection || recording.storageFailure || recording.uncertain || editor.value !== selection.before || editor.revision?.() !== selection.revision) {
        show({ kind: 'conflict', target, reason, text });
      } else accept(text, target, selection);
    } catch {
      if (current.current !== attempt) return;
      const message = recording.canMarkGap ? 'No speech recognized in this part.' : 'Could not finish. Completed parts are kept on this device.';
      show({ kind: 'retained', target, message, retry: true });
    }
  }

  function stop(interrupted: boolean) {
    const live = current.current;
    if (live?.kind === 'legacy') {
      if (interrupted) cancel();
      else live.session.stop();
      return;
    }
    if (!live) return;
    if (interrupted && live.kind === 'flushing') {
      live.interrupted = true;
      return;
    }
    if (interrupted && live.kind === 'processing') {
      live.target.recording.pause();
      show({ kind: 'retained', target: live.target, message: 'Processing paused.', retry: true });
      return;
    }
    if (!('capture' in live)) return;
    const { target, capture } = live;
    const { recording } = target;
    const flushing: Phase = { kind: 'flushing', target, interrupted, drain: capture.release() };
    show(flushing);
    void flushing.drain.then(() => {
      if (current.current !== flushing) return;
      recording.seal();
      if (recording.empty) {
        void recording.close(true).catch(() => {});
        show({ kind: 'error', message: recording.storageFailure ? 'Local recording storage unavailable.' : 'No audio captured. Check your microphone.' });
      } else if (flushing.interrupted || recording.storageFailure || document.hidden) {
        recording.pause();
        show({ kind: 'retained', target, message: recording.storageFailure ? 'Local storage stopped. Only the saved prefix is available.' : 'Recording stopped.', retry: false });
      } else void transcribe(target);
    });
  }

  async function start(destination: Destination) {
    if (document.hidden || phase?.kind !== 'choose' || !Object.is(current.current, phase)) return;
    const chosen = choices.find(route => routeKey(route) === routeKey(destination));
    if (!chosen) return;
    setPrevious(chosen);
    try { localStorage.setItem(preference, routeKey(chosen)); } catch { /* In-memory preference only. */ }
    const recording = new Recording({ id: crypto.randomUUID(), scope: recoveryScope, destination: chosen, started: Date.now() }, () => {
      const live = current.current;
      if (live && 'target' in live && live.target?.recording === recording) stop(true);
    });
    const target: Target = { selection: snapshot(latest.current), destination: chosen, recording };
    await listen(target, false);
  }

  async function listen(target: Target, resuming: boolean) {
    const { recording } = target;
    if (document.hidden || (resuming && !recording.resumeCapture())) return;
    let capture: Capture | undefined;
    try {
      capture = new Capture(packet => recording.append(packet));
      const pending: Phase = { kind: 'requesting', capture, target };
      show(pending);
      await capture.start(() => {
        if (current.current && 'capture' in current.current && current.current.capture === capture) stop(true);
      });
      if (current.current === pending && document.hidden) stop(true);
      else if (current.current === pending) show({ kind: 'listening', capture, target });
    } catch (error) {
      if (capture && (current.current?.kind !== 'requesting' || current.current.capture !== capture)) return;
      void capture?.release();
      if (resuming) {
        recording.pause();
        show({ kind: 'retained', target, message: 'Microphone unavailable. Earlier audio is still saved.', retry: false });
        return;
      }
      void recording.close(true).catch(() => {});
      const denied = error instanceof Error && error.name === 'NotAllowedError';
      show({ kind: 'error', message: denied ? 'Allow microphone access in site settings, then try again.' : 'Microphone unavailable. Check your input device.' });
    }
  }

  function recover(take: Take, discard: boolean) {
    if (take.scope !== recoveryScope || current.current?.kind !== 'choose') return;
    const destination = choices.find(item => routeKey(item) === routeKey(take.destination));
    if (!discard && !destination) return;
    if (discard) {
      const discarding: Phase = { kind: 'discarding' };
      show(discarding);
      const recording = new Recording(take, () => {}, true);
      void recording.close(true).then(() => {
        setFailedRemoval(old => old?.id === take.id ? null : old);
        if (current.current !== discarding) return;
        setRefresh(n => n + 1);
        show(null);
      }).catch(() => {
        removalFailed(take);
        if (current.current === discarding) show({ kind: 'error', message: 'Recording is open elsewhere or unavailable.' });
      });
      return;
    }
    if (!destination) return;
    const recording = new Recording({ ...take, destination }, () => {}, true);
    void transcribe({ recording, destination, selection: null });
  }

  function startBrowser() {
    const Recognizer = browserRecognizer();
    if (!Recognizer || document.hidden || current.current?.kind !== 'choose') return;
    const selection = snapshot(latest.current);
    try {
      const session = new LegacySpeech(new Recognizer());
      const active: Phase = { kind: 'legacy', session };
      show(active);
      session.start(text => {
        if (current.current !== active) return;
        const live = latest.current;
        if (live.value !== selection.before || live.revision?.() !== selection.revision) show({ kind: 'conflict', text });
        else insert(selection, text);
      }, message => {
        if (current.current !== active) return;
        show({ kind: 'error', message });
        session.cancel();
      });
    } catch {
      cancel();
      show({ kind: 'error', message: 'Browser speech unavailable.' });
    }
  }

  const actions = useRef({ cancel, stop, keep });
  useLayoutEffect(() => { actions.current = { cancel, stop, keep }; });
  useLayoutEffect(() => {
    if (!phase) return;
    const unclaim = claimTopmostEscape(() => actions.current.cancel());
    const interrupt = () => actions.current.stop(true);
    const hide = () => { if (document.hidden) interrupt(); };
    document.addEventListener('visibilitychange', hide);
    window.addEventListener('pagehide', interrupt);
    return () => {
      unclaim();
      document.removeEventListener('visibilitychange', hide);
      window.removeEventListener('pagehide', interrupt);
    };
  }, [phase]);

  const choices: Destination[] = [
    ...macRoutes,
    ...hostModels.map(model => ({ location: 'host' as const, model })),
  ];
  const recoveries = saved.filter(take => take.scope === recoveryScope);
  const removal = failedRemoval?.scope === recoveryScope ? failedRemoval : null;
  if (removal && !recoveries.some(take => take.id === removal.id)) recoveries.push(removal);
  const legacy = !!browserRecognizer();
  const label = 'Dictation';
  const selected = phase?.kind === 'choose' ? phase.selected : undefined;
  const usable = selected && choices.some(choice => routeKey(choice) === routeKey(selected));
  const button = enabled && (choices.length > 0 || legacy || previous || recoveries.length > 0) && !phase && (
    <button type="button" className="dictation-mic" aria-label="Dictate message" title="Choose dictation destination"
      onMouseDown={e => e.preventDefault()} onClick={event => {
        keyboardControl.current = event.detail === 0;
        setRefresh(n => n + 1);
        setUndo(null);
        show({ kind: 'choose', selected: previous ?? (choices.length === 1 ? choices[0] : undefined) });
      }}>
      <Mic size={19} />
    </button>
  );
  const bar = phase ? <div ref={barRef} className="dictation-bar" role="group" aria-label={label} onMouseDown={e => { if ((e.target as Element).closest('button')) e.preventDefault(); }}>
    <button type="button" onClick={cancel}>{phase.kind === 'error' ? 'Dismiss' : 'Cancel'}</button>
    {'target' in phase && phase.target && <small className="dictation-route">{routeLabel(phase.target.destination)}</small>}
    {phase.kind === 'choose' && <div className="dictation-choices">
      {recoveries.map(take => <SavedTake key={take.id} take={take} recover={recover}
        available={choices.some(choice => routeKey(choice) === routeKey(take.destination))} />)}
      {selected && !usable && <span role="status">Unavailable: {routeLabel(selected)}. Choose another option or cancel.</span>}
      {choices.length > 0 && <>
        <select aria-label="Dictation model and location" value={usable ? routeKey(selected) : ''}
          onChange={e => show({ kind: 'choose', selected: choices.find(route => routeKey(route) === e.target.value) })}>
          {!usable && <option value="" disabled>Choose a model and location</option>}
          {choices.map(route => <option key={routeKey(route)} value={routeKey(route)}>{routeLabel(route)}</option>)}
        </select>
        <button type="button" className="dictation-primary" disabled={!usable} onClick={() => { if (usable) void start(selected); }}>Record</button>
      </>}
      {legacy && <button type="button" onClick={startBrowser}>Browser service · Live</button>}
    </div>}
    {phase.kind === 'legacy' && <><span role="status">Browser service · Live</span>
      <button type="button" onClick={() => stop(false)}>Stop browser speech</button></>}
    {phase.kind === 'requesting' && <span role="status">Waiting for microphone…</span>}
    {phase.kind === 'listening' && <>
      <Meter capture={phase.capture} recording={phase.target.recording}/>
      <button type="button" onClick={() => stop(true)}>Pause</button>
      <button type="button" className="dictation-primary" aria-label="Stop recording" onClick={() => stop(false)}><Square size={14} fill="currentColor"/> Stop</button>
    </>}
    {phase.kind === 'discarding' && <span role="status">Discarding…</span>}
    {phase.kind === 'flushing' && <span role="status">Saving…</span>}
    {phase.kind === 'processing' && <><Progress recording={phase.target.recording}/><button type="button" onClick={() => stop(true)}>Pause</button></>}
    {phase.kind === 'error' && <span role="alert">{phase.message}</span>}
    {phase.kind === 'retained' && <>
      <span role="status">{phase.message}</span>
      {!phase.retry && phase.target.recording.resumable && <button type="button" onClick={() => {
        if (current.current === phase) void listen(phase.target, true);
      }}>Resume</button>}
      <button type="button" onClick={keep}>Keep</button>
      {phase.target.recording.canMarkGap && <button type="button" onClick={() => { if (current.current === phase) void transcribe(phase.target, true); }}>Mark gap and continue</button>}
      <button type="button" onClick={() => { if (current.current === phase) void transcribe(phase.target); }}>{phase.retry ? 'Retry' : 'Transcribe'}</button>
    </>}
    {phase.kind === 'conflict' && <>{phase.target && <button type="button" onClick={keep}>Keep</button>}<span role="status">{phase.reason ?? 'Draft changed.'} {phase.text}</span><button type="button" onClick={() => {
      if (current.current !== phase) return;
      const selection = snapshot(latest.current);
      if (phase.target) accept(phase.text, phase.target, selection);
      else insert(selection, phase.text);
    }}>Insert here</button></>}
  </div> : undo && <div className="dictation-bar"><button type="button" onMouseDown={e => e.preventDefault()} onClick={() => {
    if (editor.value !== undo.after || editor.revision?.() !== undo.revision) return;
    const { before, start: from, end } = undo.original;
    pendingSelection.current = { value: before, start: from, end };
    editor.change(before);
    setUndo(null);
  }}><Undo2 size={16}/> Undo dictation</button></div>;
  const notice = removal && <div className="dictation-bar" role="alert">
    Local audio could not be deleted. Open dictation and retry Discard saved audio.
  </div>;
  return { button, bar: notice ? <>{notice}{bar}</> : bar, active: phase !== null };
}
