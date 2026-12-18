import { useEffect, useId, useRef, useState } from 'react';
import { Link, useLocation } from 'react-router-dom';
import { transcriptReferenceHref } from '../transcriptReference';
import { coordinatorConversationLinkState } from './conversationReturnOrigin';
import { changeEmberRecap, readEmberRecap, type Recap, type RecapCard, type RecapFeedback, type RecapMode } from './emberRecapApi';
import './EmberRecapPanel.css';

const COVERAGE: Record<Recap['coverage'], string> = {
  off: 'No scanning or recap output.',
  paused: 'Showing the last saved recap; new messages are not being scanned.',
  catching_up: 'Catching up. Some messages in the scan window have not been covered yet.',
  caught_up: 'Caught up to the last observed Ember message in the scan window.',
  budget_limited: 'Budget limit reached. Some messages are pending; scanning resumes automatically when budget is available.',
  source_unavailable: 'Source unavailable. Some Ember messages could not be read.',
  route_unavailable: 'No eligible OpenAI or Codex route is available. Some messages are pending.',
  retrying: 'A scan failed. Some messages are pending and will be retried.',
};

const POSTURE: Record<RecapCard['posture'], string> = {
  active: 'Active',
  waiting: 'Waiting',
  revisit: 'Worth revisiting',
  dormant: 'Dormant',
  settled: 'Settled',
};

const MODE: Record<RecapMode, string> = { off: 'Off', paused: 'Paused', on: 'On' };
const format = new Intl.NumberFormat();
const observedTokens = (count: number | null) => count === null ? 'unknown' : format.format(count);

function TopicCard({ card, disabled, onFeedback }: { card: RecapCard; disabled: boolean; onFeedback: (feedback: RecapFeedback) => void }) {
  const [edit, setEdit] = useState<RecapFeedback | null>(null);
  const location = useLocation();
  const origin = `${location.pathname}${location.search}${location.hash}`;
  return (
    <article className="ember-recap__card" aria-label={card.title}>
      <div className="ember-recap__row">
        <h3>{card.title}</h3><span>{card.corrected ? 'Corrected' : POSTURE[card.posture]}</span>
      </div>
      <p><strong>{card.corrected ? 'Your correction:' : 'Where we left off:'}</strong>{' '}{card.where_left}</p>
      {card.why_now && <p><strong>Why now:</strong> {card.why_now}</p>}
      {card.claims.length > 0 && <ul className="ember-recap__claims" aria-label="Evidence">
        {card.claims.map(({ kind, text, source, corrected }, index) => {
          const href = transcriptReferenceHref(`@transcript:${source.transcript_id}#message-${source.message_id}`);
          const label = kind.replaceAll('_', ' ');
          return <li key={JSON.stringify([source.transcript_id, source.message_id, source.part, source.start, source.end, source.digest, kind, index])}>
            <span>{corrected ? 'Your correction' : label}: {text}</span>{' '}
            {href ? <Link to={href} state={coordinatorConversationLinkState(origin, href)} aria-label={`Open source ${index + 1}: ${label}`}>Source {index + 1} →</Link> : <span>Source unavailable</span>}
          </li>;
        })}
      </ul>}
      {edit === null ? <div className="ember-recap__actions">
        <button type="button" disabled={disabled} onClick={() => setEdit({ kind: 'correct', text: '' })}>Correct</button>
        <button type="button" disabled={disabled} onClick={() => setEdit({ kind: 'dismiss' })}>Dismiss</button>
      </div> : <form className="ember-recap__edit" onSubmit={(event) => {
        event.preventDefault();
        if (!disabled && (edit.kind === 'dismiss' || edit.text.trim())) onFeedback(edit);
      }}>
        {edit.kind === 'correct' ? <label>
          Correction for {card.title}
          <input type="text" value={edit.text} maxLength={240} disabled={disabled} autoFocus onChange={(event) => setEdit({ kind: 'correct', text: event.target.value })} />
        </label> : <p>Hide this topic from the recap?</p>}
        <div className="ember-recap__actions">
          <button type="submit" disabled={disabled || (edit.kind === 'correct' && !edit.text.trim())}>{edit.kind === 'correct' ? 'Save correction' : 'Confirm dismiss'}</button>
          <button type="button" disabled={disabled} onClick={() => setEdit(null)}>Cancel</button>
        </div>
      </form>}
    </article>
  );
}

function RecapContent({ onWriting }: { onWriting: (writing: boolean) => void }) {
  const request = useRef<AbortController | null>(null);
  const [recap, setRecap] = useState<Recap | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState<'more' | 'write' | null>(null);
  const [confirmRebuild, setConfirmRebuild] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    request.current = controller;
    void readEmberRecap(controller.signal).then((value) => {
      if (!controller.signal.aborted) setRecap(value);
    }).catch(() => {
      if (!controller.signal.aborted) setError('Could not load the recap. Close and reopen it to try again.');
    });
    return () => controller.abort();
  }, []);

  async function loadMore(cursor: number) {
    const signal = request.current?.signal;
    if (!signal || !recap || pending) return;
    setPending('more');
    setError(null);
    try {
      let next = await readEmberRecap(signal, cursor);
      if (!signal.aborted && next.next_cursor !== null && next.topics.every(topic => recap.topics.some(shown => shown.id === topic.id))) {
        next = await readEmberRecap(signal, next.next_cursor);
      }
      if (!signal.aborted) {
        const topics = new Map((next.mode === 'off' ? [] : [...recap.topics, ...next.topics]).map(topic => [topic.id, topic]));
        setRecap({ ...next, topics: Array.from(topics.values()) });
      }
    } catch {
      if (!signal.aborted) setError('Could not load more topics.');
    } finally {
      if (!signal.aborted) setPending(null);
    }
  }

  async function update(change: Parameters<typeof changeEmberRecap>[0]) {
    const signal = request.current?.signal;
    if (!signal || pending) return;
    onWriting(true);
    setPending('write');
    setError(null);
    let notice = '';
    try {
      if (await changeEmberRecap(change) === 'stale') {
        notice = 'The topic changed. Your feedback was not applied. Review the current card before trying again.';
      }
    } catch {
      notice = 'Could not confirm the change. Check the current recap before trying again.';
    }
    if (signal.aborted) return;
    onWriting(false);
    setRecap(null);
    setConfirmRebuild(false);
    try {
      const current = await readEmberRecap(signal);
      if (!signal.aborted) {
        setRecap(current);
        setError(notice || null);
      }
    } catch {
      if (!signal.aborted) setError(`${notice} Could not load the latest recap. Close and reopen it to try again.`.trim());
    } finally {
      if (!signal.aborted) setPending(null);
    }
  }

  return (
    <div className="ember-recap__body">
      <p>Ember scans only its local conversation and its continuations in the background when on. The initial scan covers up to 2,048 recent transcript rows across at most four transcripts; earlier history is not included.</p>
      <p>Only a configured OpenAI or Codex route for <code>gpt-6-luna</code> at Low reasoning receives excerpts: up to 8 KiB of Ember text per attempt, at most eight attempts per hour and 32 per UTC day. Opening this panel only reads saved results; it does not send a chat message or start work.</p>
      {error && <p role="alert" className="ember-recap__error">{error}</p>}
      {!recap && !error && <p role="status">{pending === 'write' ? 'Loading the updated recap…' : 'Loading saved recap…'}</p>}
      {recap && <>
        <p role="status"><strong>{MODE[recap.mode]}.</strong> {COVERAGE[recap.coverage]}</p>
        {recap.unavailable_rows > 0 && <p>{format.format(recap.unavailable_rows)} unreadable transcript rows were skipped. Later readable messages can still be indexed.</p>}
        <p>Provider: {recap.provider ?? 'No eligible route'}. Usage today (UTC): {format.format(recap.attempts_today)} attempts · {format.format(recap.input_bytes_today)} input bytes · observed tokens: {observedTokens(recap.input_tokens_today)} input / {observedTokens(recap.output_tokens_today)} output.</p>
        <div className="ember-recap__actions">
          {recap.mode !== 'on' && <button type="button" disabled={pending !== null} onClick={() => void update({ kind: 'mode', mode: 'on' })}>{recap.mode === 'off' ? 'Enable recap' : 'Resume'}</button>}
          {recap.mode === 'on' && <button type="button" disabled={pending !== null} onClick={() => void update({ kind: 'mode', mode: 'paused' })}>Pause</button>}
          {recap.mode !== 'off' && <button type="button" disabled={pending !== null} onClick={() => void update({ kind: 'mode', mode: 'off' })}>Turn off</button>}
          {recap.mode !== 'off' && !confirmRebuild && <button type="button" disabled={pending !== null} onClick={() => setConfirmRebuild(true)}>Rebuild index</button>}
        </div>
        {recap.mode !== 'off' && confirmRebuild && <div className="ember-recap__edit">
          <p>Discard the indexed topics and rebuild from the bounded scan window. Ember history, saved feedback, and today’s usage stay intact.</p>
          <div className="ember-recap__actions">
            <button type="button" disabled={pending !== null} onClick={() => void update({ kind: 'rebuild' })}>Confirm rebuild</button>
            <button type="button" disabled={pending !== null} onClick={() => setConfirmRebuild(false)}>Cancel</button>
          </div>
        </div>}
        {recap.mode !== 'off' && <>
          {recap.unmatched_feedback > 0 && <p>Feedback entries not matched to the current index: {format.format(recap.unmatched_feedback)}.</p>}
          {recap.topics.length === 0 && <p>No saved topics in the scan window.</p>}
          {recap.topics.map(card => <TopicCard key={`${card.id}:${card.revision}`} card={card} disabled={pending !== null} onFeedback={(feedback) => void update({ kind: 'feedback', topic: card, feedback })} />)}
          {(recap.topics.length > 0 || recap.next_cursor !== null) && <div className="ember-recap__row">
            <span>{recap.topics.length} shown</span>
            {recap.next_cursor !== null && <button type="button" disabled={pending !== null} onClick={() => {
              if (recap.next_cursor !== null) void loadMore(recap.next_cursor);
            }}>{pending === 'more' ? 'Loading more…' : `More topics (${recap.omitted_topics})`}</button>}
          </div>}
        </>}
      </>}
    </div>
  );
}

export function EmberRecapPanel() {
  const panel = useId();
  const [open, setOpen] = useState(false);
  const [writing, setWriting] = useState(false);
  return (
    <section className="ember-recap" aria-label="Ember recap">
      <button type="button" className="ember-recap__toggle" aria-expanded={open} aria-controls={panel} disabled={writing} onClick={() => setOpen(!open)}>
        <span aria-hidden="true">{open ? '▾' : '▸'}</span> What did we leave open?
      </button>
      <div id={panel} hidden={!open}>{open && <RecapContent onWriting={setWriting} />}</div>
    </section>
  );
}
