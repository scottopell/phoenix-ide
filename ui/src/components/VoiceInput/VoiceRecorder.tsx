import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Mic, Pause, Play, SlidersHorizontal, Square, Trash2, Undo2, X } from 'lucide-react';
import { claimTopmostEscape } from '../../hooks/topmostEscape';
import { Capture, supported } from './capture';
import { type Destination, available, previousRoute, preference, routeKey, routeLabel, macAvailable } from './destination';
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
type Held =
  | { kind: 'retained'; target: Target; message: string; retry: boolean }
  | { kind: 'conflict'; text: string; target?: Target; reason?: string };
type Phase =
  | { kind: 'choose'; selected?: Destination | undefined }
  | { kind: 'legacy'; session: LegacySpeech }
  | { kind: 'requesting' | 'listening'; capture: Capture; target: Target }
  | { kind: 'flushing'; target: Target; drain: Promise<void>; interrupted: boolean; discard: boolean }
  | { kind: 'processing'; target: Target }
  | { kind: 'discarding' }
  | Held
  | { kind: 'confirm'; held: Held }
  | { kind: 'confirm-saved'; take: Take }
  | { kind: 'error'; message: string };

function snapshot(editor: Editor): Selection {
  const field = editor.field();
  const before = editor.value;
  return { before, start: field?.selectionStart ?? before.length, end: field?.selectionEnd ?? before.length, revision: editor.revision?.() };
}

function release(phase: Phase | null, discard?: (recording: Recording) => void): void {
  if (phase?.kind === 'confirm') return release(phase.held, discard);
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
    if (discard) discard(recording);
    else void recording.close(false).catch(() => {});
  }
}

export function useDictation(editor: Editor) {
  const latest = useRef(editor);
  const current = useRef<Phase | null>(null);
  const [phase, render] = useState<Phase | null>(null);
  const [hostModels, setHostModels] = useState<Destination[]>([]);
  const [macRoutes, setMacRoutes] = useState<Destination[]>([]);
  const [previous, setPrevious] = useState(previousRoute);
  const [loading, setLoading] = useState({ host: supported(), mac: supported() });
  const restoreEditor = useRef(false);
  const [undo, setUndo] = useState<{ original: Selection; after: string; revision: unknown } | null>(null);
  const pendingSelection = useRef<{ value: string; start: number; end: number } | null>(null);
  const { enabled, scope } = editor;
  const recoveryScope = editor.recoveryScope ?? `thread:${scope ?? ''}`;
  const [saved, setSaved] = useState<Take[]>([]);
  const [refresh, setRefresh] = useState(0);
  const [storageWarnings, setStorageWarnings] = useState<Map<string, string>>(() => new Map());
  const [failedRemovals, setFailedRemovals] = useState<Take[]>([]);
  async function discardRecording(recording: Recording) {
    const { take } = recording;
    try {
      await recording.close(true);
      setFailedRemovals(old => old.filter(item => item.id !== take.id));
      setSaved(old => old.filter(item => item.id !== take.id));
      return true;
    } catch {
      setFailedRemovals(old => old.some(item => item.id === take.id) ? old : [...old, take]);
      return false;
    } finally {
      setRefresh(n => n + 1);
    }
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
    const panel = barRef.current;
    if (phase?.kind === 'confirm' || phase?.kind === 'confirm-saved') {
      panel?.querySelector<HTMLButtonElement>('[data-safe]')?.focus({ preventScroll: true });
    } else if (!phase) {
      if ((keyboardControl.current || restoreEditor.current) && document.activeElement === document.body) {
        latest.current.field()?.focus({ preventScroll: true });
      }
      keyboardControl.current = restoreEditor.current = false;
    } else if (document.activeElement === document.body && (keyboardControl.current || restoreEditor.current)) {
      (panel?.querySelector<HTMLButtonElement>('button.dictation-primary:enabled')
        ?? panel?.querySelector<HTMLButtonElement>('button:not(.dictation-discard):enabled'))?.focus({ preventScroll: true });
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
    release(previous, recording => { void discardRecording(recording); });
  }

  useLayoutEffect(() => {
    render(null);
    setUndo(null);
    return () => {
      keyboardControl.current = restoreEditor.current = false;
      const old = current.current;
      current.current = null;
      if (old) latest.current.ownership?.(false);
      release(old);
    };
  }, [scope, enabled]);

  useEffect(() => {
    if (!supported()) return;
    const controller = new AbortController();
    let hostGeneration = 0;
    const check = () => {
      const request = ++hostGeneration;
      setLoading(old => ({ ...old, host: true }));
      void available(controller.signal).then(ok => {
        if (!controller.signal.aborted && request === hostGeneration) setHostModels(ok);
      }).catch(() => { if (!controller.signal.aborted && request === hostGeneration) setHostModels([]); })
        .finally(() => { if (!controller.signal.aborted && request === hostGeneration) setLoading(old => ({ ...old, host: false })); });
    };
    let generation = 0;
    const checkMac = () => {
      const own = ++generation;
      setLoading(old => ({ ...old, mac: true }));
      void macAvailable().catch(() => []).then(ok => {
        if (!controller.signal.aborted && own === generation) {
          setMacRoutes(ok);
          setLoading(old => ({ ...old, mac: false }));
        }
      });
    };
    const resetMac = () => {
      generation++;
      setLoading(old => ({ ...old, mac: true }));
      setMacRoutes([]);
      const live = current.current;
      if (!live) return;
      const owned = live.kind === 'confirm' ? live.held : live;
      const destination = 'target' in owned ? owned.target?.destination : null;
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
    const active = current.current;
    const previous = active?.kind === 'confirm' ? active.held : active;
    show(null);
    if (!previous || !('target' in previous) || !previous.target) return;
    const { recording } = previous.target;
    const drain = 'capture' in previous ? previous.capture.release() : previous.kind === 'flushing' ? previous.drain : Promise.resolve();
    const warn = (message: string) => setStorageWarnings(old => new Map(old).set(recoveryScope, message));
    void drain.then(async () => {
      await recording.close(false);
      setRefresh(n => n + 1);
      if (recording.storageFailure) {
        warn(recording.seconds ? 'Only part of the recording was saved.' : 'Storage failed. No audio was saved.');
      }
    }).catch(() => warn('Could not confirm local storage. Check saved audio.'));
  }

  function accept(text: string, target: Target, selection: Selection) {
    insert(selection, text);
    void discardRecording(target.recording);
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

  function stop(interrupted: boolean, discard = false) {
    const live = current.current;
    if (live?.kind === 'legacy') {
      if (interrupted) {
        const text = live.session.cancel();
        if (text) {
          const held: Held = { kind: 'conflict', text, reason: 'Browser result · no audio copy' };
          show(discard ? { kind: 'confirm', held } : held);
        } else show(null);
      } else live.session.stop();
      return;
    }
    if (!live) return;
    if (interrupted && live.kind === 'flushing') {
      live.interrupted = true;
      live.discard = discard;
      return;
    }
    if (interrupted && live.kind === 'processing') {
      live.target.recording.pause();
      const held: Held = { kind: 'retained', target: live.target, message: 'Processing paused.', retry: true };
      show(discard ? { kind: 'confirm', held } : held);
      return;
    }
    if (!('capture' in live)) return;
    const { target, capture } = live;
    const { recording } = target;
    const flushing: Phase = { kind: 'flushing', target, interrupted, discard, drain: capture.release() };
    show(flushing);
    void flushing.drain.then(() => {
      if (current.current !== flushing) return;
      recording.seal();
      if (recording.empty) {
        void recording.close(true).catch(() => {});
        if (flushing.interrupted && !recording.storageFailure) show(null);
        else show({ kind: 'error', message: recording.storageFailure ? 'Local recording storage unavailable.' : 'No audio captured. Check your microphone.' });
      } else if (flushing.interrupted || recording.storageFailure || document.hidden) {
        recording.pause();
        const held: Held = { kind: 'retained', target, message: recording.storageFailure ? 'Storage stopped. Only the saved portion is available.' : 'Recording paused.', retry: false };
        show(flushing.discard ? { kind: 'confirm', held } : held);
      } else void transcribe(target);
    });
  }

  async function start(destination: Destination) {
    if (document.hidden || (phase && phase.kind !== 'choose') || current.current !== phase) return;
    const chosen = choices.find(route => routeKey(route) === routeKey(destination));
    if (!chosen) return;
    setPrevious(chosen);
    try { localStorage.setItem(preference, routeKey(chosen)); } catch { /* In-memory preference only. */ }
    const recording = new Recording({ id: crypto.randomUUID(), scope: recoveryScope, destination: chosen, started: Date.now() }, () => {
      const live = current.current;
      if (live && 'target' in live && live.target?.recording === recording) stop(true);
    });
    const target: Target = { selection: null, destination: chosen, recording };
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
      if (!resuming) target.selection = snapshot(latest.current);
      await capture.start(() => {
        if (current.current && 'capture' in current.current && current.current.capture === capture) stop(true);
      });
      if (current.current === pending && document.hidden) stop(true);
      else if (current.current === pending) {
        recording.prepare();
        show({ kind: 'listening', capture, target });
      }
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
    if (take.scope !== recoveryScope) return;
    const owner = current.current;
    if (discard && owner?.kind === 'choose') { show({ kind: 'confirm-saved', take }); return; }
    if (discard ? owner?.kind !== 'confirm-saved' || owner.take !== take : owner?.kind !== 'choose') return;
    const destination = choices.find(item => routeKey(item) === routeKey(take.destination));
    if (!discard && !destination) return;
    if (discard) {
      const discarding: Phase = { kind: 'discarding' };
      show(discarding);
      const recording = new Recording(take, () => {}, true);
      void discardRecording(recording).then(removed => {
        if (current.current === discarding) show(removed ? null : { kind: 'error', message: 'Recording is open elsewhere or unavailable.' });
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
    try {
      const session = new LegacySpeech(new Recognizer());
      const active: Phase = { kind: 'legacy', session };
      show(active);
      const selection = snapshot(latest.current);
      session.start(text => {
        if (current.current !== active) return;
        const live = latest.current;
        if (live.value !== selection.before || live.revision?.() !== selection.revision) show({ kind: 'conflict', text });
        else insert(selection, text);
      }, message => {
        if (current.current !== active) return;
        const text = session.cancel();
        if (text) show({ kind: 'conflict', text, reason: 'Browser speech ended. Review the available text.' });
        else show({ kind: 'error', message });
      });
    } catch {
      cancel();
      show({ kind: 'error', message: 'Browser speech unavailable.' });
    }
  }

  function escape() {
    const live = current.current;
    if (!live || live.kind === 'discarding') return;
    if (live.kind === 'confirm') { show(live.held); return; }
    if (live.kind === 'confirm-saved') { show({ kind: 'choose', selected: previous }); return; }
    if (live.kind === 'legacy') { stop(true); return; }
    if (live.kind === 'conflict' && !live.target) return;
    if ('target' in live) { keep(); return; }
    show(null);
  }

  function discard() {
    const live = current.current;
    if (live?.kind === 'conflict' || live?.kind === 'retained') show({ kind: 'confirm', held: live });
    else stop(true, true);
  }

  const actions = useRef({ escape, stop, keep });
  useLayoutEffect(() => { actions.current = { escape, stop, keep }; });
  useLayoutEffect(() => {
    if (!phase) return;
    const unclaim = claimTopmostEscape(() => actions.current.escape());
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
    ...hostModels,
  ];
  const recoveries = saved.filter(take => take.scope === recoveryScope);
  const failures = failedRemovals.filter(take => take.scope === recoveryScope);
  for (const failure of failures) {
    if (!recoveries.some(take => take.id === failure.id)) recoveries.push(failure);
  }
  const legacy = !!browserRecognizer();
  const defaultChoice = previous
    ? choices.find(choice => routeKey(choice) === routeKey(previous))
    : !loading.host && !loading.mac && choices.length === 1 ? choices[0] : undefined;
  const selected = phase?.kind === 'choose' ? phase.selected : undefined;
  const usable = selected && choices.find(choice => routeKey(choice) === routeKey(selected));
  const hasOptions = enabled && (choices.length || legacy || previous || recoveries.length) && !phase;
  const startOrChoose = (direct: boolean, keyboard: boolean) => {
    if (current.current) return;
    keyboardControl.current = keyboard;
    restoreEditor.current = latest.current.field() === document.activeElement;
    setRefresh(n => n + 1);
    setUndo(null);
    if (direct && defaultChoice) void start(defaultChoice);
    else show({ kind: 'choose', selected: previous ?? defaultChoice });
  };
  const button = hasOptions ? <div className="dictation-launch">
    <button type="button" className="dictation-mic" aria-label="Dictate message"
      title={defaultChoice ? `Record · ${routeLabel(defaultChoice)}` : 'Choose dictation model'}
      onMouseDown={e => e.preventDefault()} onClick={event => startOrChoose(true, event.detail === 0)}>
      <Mic size={19} aria-hidden="true" />
    </button>
    <button type="button" className="dictation-settings" aria-label="Dictation options and saved audio"
      title="Change model or recover audio" onMouseDown={e => e.preventDefault()}
      onClick={event => startOrChoose(false, event.detail === 0)}>
      <SlidersHorizontal size={16} aria-hidden="true" />
      {recoveries.length > 0 && <span className="dictation-saved-count">{recoveries.length}</span>}
    </button>
  </div> : null;
  const confirming = phase?.kind === 'confirm' || phase?.kind === 'confirm-saved';
  const owned = phase?.kind === 'confirm' ? phase.held : phase;
  const target = owned && 'target' in owned ? owned.target : undefined;
  const route = phase?.kind === 'confirm-saved' ? phase.take.destination : target?.destination ?? usable;
  const status = () => {
    if (!phase) return '';
    switch (phase.kind) {
      case 'choose': return 'Dictation';
      case 'confirm': return phase.held.target ? 'Discard recording?' : 'Discard browser text?';
      case 'confirm-saved': return 'Discard saved recording?';
      case 'discarding': return 'Discarding…';
      case 'legacy': return 'Listening';
      case 'processing': return 'Transcribing';
      case 'flushing': return 'Saving…';
      case 'retained': return phase.retry ? 'Transcription paused' : 'Paused';
      case 'requesting': return 'Waiting for microphone…';
      case 'listening': return 'Recording';
      case 'conflict': return 'Review transcript';
      case 'error': return 'Dictation unavailable';
    }
  };
  const discardButton = <button type="button" className="dictation-discard" onClick={discard}>
    <Trash2 size={16} aria-hidden="true"/> Discard
  </button>;
  const hint = <span className="dictation-hint">Adds text to your draft. Never sends.</span>;
  const bar = phase ? <div ref={barRef} className={`dictation-bar is-${confirming ? 'confirm' : phase.kind}`}
    role={confirming ? 'alertdialog' : 'group'} aria-label={confirming ? status() : 'Dictation'}
    onMouseDown={e => { if ((e.target as Element).closest('button')) e.preventDefault(); }}>
    <div className="dictation-head">
      <strong className="dictation-status" role="status">{status()}</strong>
      {route && phase.kind !== 'choose' && <span className="dictation-route">{routeLabel(route)}</span>}
      {phase.kind === 'legacy' && <span className="dictation-route">Browser service · Live</span>}
      {phase.kind === 'choose' && <button type="button" aria-label="Close dictation options" onClick={escape}><X size={17} /></button>}
    </div>
    {phase.kind === 'choose' && <div className="dictation-choices">
      {selected && !usable && <span role="status">Unavailable: {routeLabel(selected)}. Choose another option.</span>}
      {choices.length > 0 && <>
        <select aria-label="Dictation model and location" value={usable ? routeKey(usable) : ''}
          onChange={e => show({ kind: 'choose', selected: choices.find(choice => routeKey(choice) === e.target.value) })}>
          {!usable && <option value="" disabled>Choose a model and location</option>}
          {choices.map(choice => <option key={routeKey(choice)} value={routeKey(choice)}>{routeLabel(choice)}</option>)}
        </select>
        <button type="button" className="dictation-primary" disabled={!usable} onClick={() => { if (usable) void start(usable); }}>Record</button>
      </>}
      {legacy && <button type="button" className="dictation-secondary" onClick={startBrowser}>Browser service · Live</button>}
      {recoveries.length > 0 && <strong className="dictation-saved-title">Saved on this device</strong>}
      {recoveries.map(take => <SavedTake key={take.id} take={take} recover={recover}
        available={choices.some(choice => routeKey(choice) === routeKey(take.destination))} />)}
    </div>}
    {confirming && <>
      <div className="dictation-body">{phase.kind === 'confirm' && !phase.held.target
        ? 'This recognized text cannot be recovered.' : 'This permanently deletes the saved audio on this device.'} Your draft stays unchanged.</div>
      <div className="dictation-actions">
        <button type="button" data-safe className="dictation-secondary" onClick={escape}>
          {phase.kind === 'confirm' && !phase.held.target ? 'Keep text' : 'Keep recording'}
        </button>
        <button type="button" className="dictation-danger" onClick={() => {
          if (current.current !== phase) return;
          if (phase.kind === 'confirm-saved') recover(phase.take, true);
          else cancel();
        }}>Discard permanently</button>
      </div>
    </>}
    {phase.kind === 'legacy' && <>
      <span className="dictation-body">Your browser may transmit speech now. No audio copy is kept.</span>
      <div className="dictation-actions">
        <button type="button" className="dictation-primary" onClick={() => stop(false)}>Stop browser speech</button>
      </div>{hint}
    </>}
    {phase.kind === 'requesting' && <button type="button" className="dictation-secondary" onClick={escape}>Cancel</button>}
    {phase.kind === 'listening' && <>
      <Meter capture={phase.capture} recording={phase.target.recording}/>
      <div className="dictation-actions">{discardButton}<span className="dictation-spacer"/>
        <button type="button" className="dictation-secondary" onClick={() => stop(true)}><Pause size={16} aria-hidden="true"/> Pause</button>
        <button type="button" className="dictation-primary" onClick={() => stop(false)}><Square size={13} fill="currentColor" aria-hidden="true"/> Stop &amp; transcribe</button>
      </div>{hint}
    </>}
    {phase.kind === 'processing' && <>
      <Progress recording={phase.target.recording}/>
      <div className="dictation-actions">{discardButton}<span className="dictation-spacer"/>
        <button type="button" className="dictation-secondary" onClick={() => stop(true)}>Pause</button></div>{hint}
    </>}
    {phase.kind === 'error' && <><span className="dictation-body" role="alert">{phase.message}</span><button type="button" onClick={escape}>Dismiss</button></>}
    {phase.kind === 'retained' && <>
      <span className="dictation-body">{phase.message === 'Recording paused.'
        ? `Audio on this device · ${Math.floor(phase.target.recording.elapsed / 60)}:${String(Math.floor(phase.target.recording.elapsed % 60)).padStart(2, '0')}`
        : phase.message}</span>
      <div className="dictation-actions">{discardButton}<span className="dictation-spacer"/>
        <button type="button" onClick={keep}>Keep</button>
        {!phase.retry && phase.target.recording.resumable && <button type="button" className="dictation-secondary" onClick={() => {
          if (current.current === phase) void listen(phase.target, true);
        }}><Play size={15} aria-hidden="true"/> Resume</button>}
        {phase.target.recording.canMarkGap && <button type="button" onClick={() => { if (current.current === phase) void transcribe(phase.target, true); }}>Mark gap and continue</button>}
        <button type="button" className="dictation-primary" onClick={() => { if (current.current === phase) void transcribe(phase.target); }}>{phase.retry ? 'Retry' : 'Transcribe'}</button>
      </div>{hint}
    </>}
    {phase.kind === 'conflict' && <>
      <span className="dictation-body">{phase.reason ?? 'Draft changed.'} {phase.text}</span>
      <div className="dictation-actions">{discardButton}<span className="dictation-spacer"/>
        {phase.target && <button type="button" onClick={keep}>Keep</button>}
        <button type="button" className="dictation-primary" onClick={() => {
          if (current.current !== phase) return;
          const selection = snapshot(latest.current);
          if (phase.target) accept(phase.text, phase.target, selection);
          else insert(selection, phase.text);
        }}>Insert here</button>
      </div>
    </>}
  </div> : undo && <div className="dictation-bar is-undo"><button type="button" onMouseDown={e => e.preventDefault()} onClick={() => {
    if (editor.value !== undo.after || editor.revision?.() !== undo.revision) return;
    const { before, start: from, end } = undo.original;
    pendingSelection.current = { value: before, start: from, end };
    editor.change(before);
    setUndo(null);
  }}><Undo2 size={16}/> Undo dictation</button></div>;
  const warning = storageWarnings.get(recoveryScope);
  const alert = warning && <div className="dictation-bar is-error" role="alert">
    <span>{warning}</span><button type="button" aria-label="Dismiss storage warning" onClick={() => {
      setStorageWarnings(old => { const next = new Map(old); next.delete(recoveryScope); return next; });
    }}><X size={16} /></button>
  </div>;
  const notice = failures.length > 0 && <div className="dictation-bar" role="alert">
    Local audio could not be deleted. Open dictation options and retry Discard saved audio.
  </div>;
  const replacesField = !editor.value && !!phase && !['choose', 'error', 'confirm-saved', 'discarding'].includes(phase.kind);
  return { button, bar: notice || alert ? <>{alert}{notice}{bar}</> : bar, active: phase !== null, replacesField };
}
