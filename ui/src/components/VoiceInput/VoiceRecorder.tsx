import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Mic, Square, Undo2 } from 'lucide-react';
import { claimTopmostEscape } from '../../hooks/topmostEscape';
import { Capture, supported } from './capture';
import { type Destination, type Model, available, previousRoute, preference, routeKey, routeLabel, macAvailable, submit } from './destination';
import { browserRecognizer, LegacySpeech } from './legacy';
import { Meter } from './Meter';
import './VoiceInput.css';

type Editor = {
  scope: string | undefined;
  enabled: boolean;
  value: string;
  field: () => HTMLTextAreaElement | null;
  change: (text: string) => void;
  revision?: () => unknown;
  ownership?: (active: boolean) => void;
};

type Selection = { before: string; start: number; end: number; revision: unknown };
type Target = { selection: Selection; destination: Destination };
type Phase =
  | { kind: 'choose'; selected?: Destination | undefined }
  | { kind: 'legacy-consent' }
  | { kind: 'legacy'; session: LegacySpeech }
  | { kind: 'requesting' | 'listening'; capture: Capture; target: Target }
  | { kind: 'processing'; request: AbortController; destination: Destination }
  | { kind: 'retained'; clip: Blob; target: Target; message: string; retry: boolean }
  | { kind: 'conflict'; text: string }
  | { kind: 'error'; message: string };

function snapshot(editor: Editor): Selection {
  const field = editor.field();
  const before = editor.value;
  return { before, start: field?.selectionStart ?? before.length, end: field?.selectionEnd ?? before.length, revision: editor.revision?.() };
}

function release(phase: Phase | null) {
  if (phase?.kind === 'legacy') phase.session.cancel();
  if (phase?.kind === 'processing') phase.request.abort();
  if (phase && 'capture' in phase) phase.capture.release();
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
    release(previous);
  }

  useLayoutEffect(() => {
    render(null);
    setUndo(null);
    return () => {
      keyboardControl.current = false;
      const old = current.current;
      current.current = null;
      if (old) latest.current.ownership?.(false);
      release(old);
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
      const destination = 'target' in live ? live.target.destination : live.kind === 'processing' ? live.destination : null;
      if (destination?.location === 'mac') {
        actions.current.cancel();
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

  async function transcribe(clip: Blob, target: Target) {
    const { destination, selection } = target;
    const request = new AbortController();
    const attempt: Phase = { kind: 'processing', request, destination };
    show(attempt);
    const timer = window.setTimeout(() => request.abort(), 60_000);
    const forget = () => {
      if (destination.location === 'mac') setMacRoutes(routes => routes.filter(r => r.model !== destination.model));
      else setHostModels(ids => ids.filter(id => id !== destination.model));
    };
    let message = `Could not transcribe on ${routeLabel(destination)}.`;
    try {
      const { status, text } = await submit(destination, clip, request.signal);
      if (current.current !== attempt) return;
      request.signal.throwIfAborted();
      if ([401, 403, 404, 503].includes(status)) forget();
      if (status === 422) { show({ kind: 'error', message: 'No speech detected. Record again.' }); return; }
      if (status === 429) message = 'Transcriber is busy.';
      if (text) {
        if (destination.location === 'mac') setMacRoutes(routes => routes.some(r => r.model === destination.model) ? routes : [...routes, destination]);
        else setHostModels(ids => ids.includes(destination.model) ? ids : [...ids, destination.model]);
        const live = latest.current;
        if (live.value !== selection.before || live.revision?.() !== selection.revision) {
          show({ kind: 'conflict', text });
        } else insert(selection, text);
        return;
      }
    } catch {
      if (destination.location === 'mac' && current.current === attempt) forget();
    } finally { clearTimeout(timer); }
    if (current.current === attempt) show({ kind: 'retained', clip, target, message, retry: true });
  }

  function stop(interrupted: boolean) {
    const live = current.current;
    if (live?.kind === 'legacy') {
      if (interrupted) cancel();
      else live.session.stop();
      return;
    }
    if (!live || !('capture' in live)) return;
    const clip = live.capture.release();
    if (!clip.size) show({ kind: 'error', message: 'No audio captured. Check your microphone.' });
    else if (interrupted) show({ kind: 'retained', clip, target: live.target, message: 'Recording stopped.', retry: false });
    else void transcribe(clip, live.target);
  }

  async function start(destination: Destination) {
    if (document.hidden || phase?.kind !== 'choose' || !Object.is(current.current, phase)) return;
    const availableRoute = choices.find(route => routeKey(route) === routeKey(destination));
    if (!availableRoute) return;
    setPrevious(destination);
    try { localStorage.setItem(preference, routeKey(destination)); } catch { /* In-memory preference only. */ }
    const target = { selection: snapshot(latest.current), destination: availableRoute };
    let capture: Capture | undefined;
    try {
      capture = new Capture();
      const pending: Phase = { kind: 'requesting', capture, target };
      show(pending);
      await capture.start(() => {
        if (current.current && 'capture' in current.current && current.current.capture === capture) stop(true);
      });
      if (current.current === pending && document.hidden) stop(true);
      else if (current.current === pending) show({ kind: 'listening', capture, target });
    } catch (error) {
      if (capture && (current.current?.kind !== 'requesting' || current.current.capture !== capture)) return;
      capture?.release();
      const denied = error instanceof Error && error.name === 'NotAllowedError';
      show({ kind: 'error', message: denied ? 'Allow microphone access in site settings, then try again.' : 'Microphone unavailable. Check your input device.' });
    }
  }

  function startBrowser() {
    const Recognizer = browserRecognizer();
    if (!Recognizer || document.hidden || current.current?.kind !== 'legacy-consent') return;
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

  const actions = useRef({ cancel, stop });
  useLayoutEffect(() => { actions.current = { cancel, stop }; });
  useLayoutEffect(() => {
    if (!phase) return;
    const unclaim = claimTopmostEscape(() => actions.current.cancel());
    const interrupt = () => actions.current.stop(true);
    const hide = () => { if (document.hidden) interrupt(); };
    document.addEventListener('visibilitychange', hide);
    window.addEventListener('pagehide', interrupt);
    const timer = phase.kind === 'retained' ? window.setTimeout(() => {
      if (current.current === phase) show({ kind: 'error', message: 'Recording expired. Record again.' });
    }, 120_000) : undefined;
    return () => {
      unclaim();
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', hide);
      window.removeEventListener('pagehide', interrupt);
    };
  }, [phase]);

  const choices: Destination[] = [
    ...macRoutes,
    ...hostModels.map(model => ({ location: 'host' as const, model })),
  ];
  const legacy = !!browserRecognizer();
  const label = 'Dictation';
  const selected = phase?.kind === 'choose' ? phase.selected : undefined;
  const usable = selected && choices.some(choice => routeKey(choice) === routeKey(selected));
  const button = enabled && (choices.length > 0 || legacy || previous) && !phase && (
    <button type="button" className="dictation-mic" aria-label="Dictate message" title="Choose dictation destination"
      onMouseDown={e => e.preventDefault()} onClick={event => {
        keyboardControl.current = event.detail === 0;
        setUndo(null);
        show({ kind: 'choose', selected: previous ?? (choices.length === 1 ? choices[0] : undefined) });
      }}>
      <Mic size={19} />
    </button>
  );
  const bar = phase ? <div ref={barRef} className="dictation-bar" role="group" aria-label={label} onMouseDown={e => { if ((e.target as Element).closest('button')) e.preventDefault(); }}>
    <button type="button" onClick={cancel}>{phase.kind === 'error' ? 'Dismiss' : 'Cancel'}</button>
    {phase.kind === 'choose' && <div className="dictation-choices">
      {selected && !usable && <span role="status">Unavailable: {routeLabel(selected)}. Choose another option or cancel.</span>}
      {choices.length > 0 && <>
        <select aria-label="Dictation model and location" value={usable ? routeKey(selected) : ''}
          onChange={e => show({ kind: 'choose', selected: choices.find(route => routeKey(route) === e.target.value) })}>
          {!usable && <option value="" disabled>Choose a model and location</option>}
          {choices.map(route => <option key={routeKey(route)} value={routeKey(route)}>{routeLabel(route)}</option>)}
        </select>
        <button type="button" className="dictation-primary" disabled={!usable} onClick={() => { if (usable) void start(selected); }}>Record</button>
      </>}
      {legacy && <button type="button" onClick={() => show({ kind: 'legacy-consent' })}>Browser speech (legacy)…</button>}
    </div>}
    {phase.kind === 'legacy-consent' && <div className="dictation-choices">
      <span>Your browser may send audio to its speech service immediately, before Stop. Cancel cannot recall it. No clip is kept for retry.</span>
      <button type="button" onClick={startBrowser}>Start browser speech</button>
    </div>}
    {phase.kind === 'legacy' && <><span role="status">Listening via browser speech…</span>
      <button type="button" onClick={() => stop(false)}>Stop browser speech</button></>}
    {phase.kind === 'requesting' && <span role="status">Waiting for microphone…</span>}
    {phase.kind === 'listening' && <><Meter capture={phase.capture}/><button type="button" className="dictation-primary" aria-label="Stop recording" onClick={() => stop(false)}><Square size={14} fill="currentColor"/> Stop</button></>}
    {phase.kind === 'processing' && <span role="status">Transcribing on {routeLabel(phase.destination)}…</span>}
    {phase.kind === 'error' && <span role="alert">{phase.message}</span>}
    {phase.kind === 'retained' && <><span role="status">{phase.message} Clip kept for 2 min.</span><button type="button" onClick={() => { if (current.current === phase) void transcribe(phase.clip, phase.target); }}>{phase.retry ? 'Retry' : 'Transcribe'}</button></>}
    {phase.kind === 'conflict' && <><span role="status">Draft changed. {phase.text}</span><button type="button" onClick={() => { if (current.current === phase) insert(snapshot(latest.current), phase.text); }}>Insert here</button></>}
  </div> : undo && <div className="dictation-bar"><button type="button" onMouseDown={e => e.preventDefault()} onClick={() => {
    if (editor.value !== undo.after || editor.revision?.() !== undo.revision) return;
    const { before, start: from, end } = undo.original;
    pendingSelection.current = { value: before, start: from, end };
    editor.change(before);
    setUndo(null);
  }}><Undo2 size={16}/> Undo dictation</button></div>;
  return { button, bar, active: phase !== null };
}
