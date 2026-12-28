import type { ReactNode } from 'react';
import { Link, useLocation } from 'react-router-dom';
import { CopyButton } from './CopyButton';
import { safePrefix } from '../utils/textBounds';
import { coordinatorConversationLinkState } from './conversationReturnOrigin';
import './CoordinatorManagementToolViews.css';
import {
  clip,
  isWatchSnapshot,
  priorityLabel,
  safeNavigation,
  sendOutcomeLabel,
  shortId,
  type ActionView,
  type AnswerView,
  type CoordinatorToolView,
  type DecideView,
  type InspectView,
  type LocalSendOutcome,
  type PeerLabel,
  type RemoteNavigation,
  type RemoteSubscriptionRow,
  type SendView,
  type Tone,
  type UnwatchOutcome,
  type WatchSnapshot,
  type WatchView,
} from './coordinatorToolSummary';

export type SendConversationOutcome = LocalSendOutcome;

const RAW_RESULT_LIMIT = 20_000;

// ---------------------------------------------------------------------------
// Local conversation links and the long-standing local cards
// ---------------------------------------------------------------------------

function canonicalTargetLink(target: string | undefined, conversationId: string | undefined) {
  if (!conversationId) return null;
  if (target?.startsWith('@conv:')) {
    return `/c/${encodeURIComponent(target.slice('@conv:'.length))}`;
  }
  const transcript = target?.startsWith('@transcript:') ? target.slice('@transcript:'.length) : conversationId;
  return transcript ? `/c/${encodeURIComponent(transcript)}?source_transcript=${encodeURIComponent(transcript)}` : null;
}

function CoordinatorConversationLink({ to, children }: { to: string; children: ReactNode }) {
  const location = useLocation();
  return (
    <Link
      to={to}
      state={coordinatorConversationLinkState(`${location.pathname}${location.search}${location.hash}`, to)}
    >
      {children}
    </Link>
  );
}

export function SendConversationMessageView({ response }: { response: SendConversationOutcome }) {
  const link = canonicalTargetLink(response.target, response.conversation_id);
  const label = response.outcome === 'queued_as_steering'
    ? 'Queued as steering'
    : response.outcome === 'delivered'
      ? 'Delivered'
      : 'Rejected';
  return (
    <div className={`coordinator-result-card coordinator-send-${response.outcome}`}>
      <div className="coordinator-result-heading"><strong>{label}</strong></div>
      <div className="coordinator-result-row">
        <span>Recipient</span>
        {link ? <CoordinatorConversationLink to={link}>{response.display_name ?? 'Open conversation'}</CoordinatorConversationLink> : <code>{response.target ?? 'Unresolved'}</code>}
      </div>
      {response.conversation_id && <div className="coordinator-result-row"><span>Transcript</span><CoordinatorConversationLink to={`/c/${encodeURIComponent(response.conversation_id)}?source_transcript=${encodeURIComponent(response.conversation_id)}`}>{response.outcome === 'rejected' ? 'Open target transcript' : 'Open receiving transcript'}</CoordinatorConversationLink></div>}
      <details><summary>IDs</summary><code>{response.target ?? 'Unresolved'}</code>{response.conversation_id && <code>{response.conversation_id}</code>}<code>{response.message_id}</code>{response.reason_code && <code>{response.reason_code}</code>}</details>
      {response.outcome !== 'rejected' && <p className="coordinator-result-note">Accepted by Phoenix; recipient understanding or completion is not implied.</p>}
      {response.outcome === 'rejected' && <p className="coordinator-result-error">{response.message ?? response.reason_code ?? 'Message rejected'}</p>}
    </div>
  );
}

function WatchLink({ watch }: { watch: WatchSnapshot }) {
  return (
    <li className="coordinator-watch-row">
      <CoordinatorConversationLink to={`/c/${encodeURIComponent(watch.product_conversation_id)}`}>{watch.display_name ?? 'Open conversation'}</CoordinatorConversationLink>
      <CoordinatorConversationLink to={`/c/${encodeURIComponent(watch.current_transcript_id)}?source_transcript=${encodeURIComponent(watch.current_transcript_id)}`}>current transcript</CoordinatorConversationLink>
      <span>{watch.current_state?.type ?? 'active'}</span>
      {watch.project_path && <code>{watch.project_path}</code>}
      <details><summary>IDs</summary><code>{watch.product_conversation_id}</code><code>{watch.current_transcript_id}</code></details>
    </li>
  );
}

export function UnwatchResultView({ response }: { response: UnwatchOutcome }) {
  return (
    <div className="coordinator-result-card">
      <strong>{response.ended ? 'Watch ended' : 'Watch not found'}</strong>
      <CoordinatorConversationLink to={`/c/${encodeURIComponent(response.product_conversation_id)}`}>@conv:{response.product_conversation_id}</CoordinatorConversationLink>
    </div>
  );
}

export function WatchingResultView({ response }: { response: unknown }) {
  const watches = Array.isArray(response) ? response : [response];
  const valid = watches.filter(isWatchSnapshot);
  if (valid.length === 0) return <div className="coordinator-result-card">No active watches.</div>;
  return <div className="coordinator-result-card"><strong>Watching</strong><ul className="coordinator-watch-list">{valid.map((watch) => <WatchLink key={watch.product_conversation_id} watch={watch} />)}</ul></div>;
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

function Badge({ tone, children }: { tone: Tone; children: ReactNode }) {
  return <span className={`cmt-badge cmt-badge-${tone}`}>{children}</span>;
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return <div className="coordinator-result-row"><span>{label}</span><div className="cmt-value">{children}</div></div>;
}

function PeerRow({ peer }: { peer: PeerLabel | null }) {
  if (!peer) return null;
  return <Row label="Peer"><span title={peer.full}>{peer.label}</span></Row>;
}

function Disclosure({ summary, children }: { summary: string; children: ReactNode }) {
  return <details className="cmt-details"><summary>{summary}</summary>{children}</details>;
}

function RawResult({ text }: { text: string }) {
  return (
    <Disclosure summary="Raw result">
      <div className="cmt-raw">
        <pre className="cmt-pre">{safePrefix(text, RAW_RESULT_LIMIT)}</pre>
        <CopyButton text={text} title="Copy output" />
      </div>
    </Disclosure>
  );
}

function IdList({ rows }: { rows: Array<[string, string | null | undefined]> }) {
  const present = rows.filter((row): row is [string, string] => typeof row[1] === 'string' && row[1].length > 0);
  if (present.length === 0) return null;
  return (
    <Disclosure summary="IDs">
      <dl className="cmt-ids">
        {present.map(([label, value]) => <div key={label}><dt>{label}</dt><dd><code>{value}</code></dd></div>)}
      </dl>
    </Disclosure>
  );
}

/** A peer-supplied navigation target: external http(s) only, else inert text. */
function PeerNavigation({ nav, children }: { nav: RemoteNavigation | null; children: ReactNode }) {
  if (!nav) return null;
  const target = nav.kind === 'peer' ? safeNavigation(nav.value, false) : null;
  if (target?.kind === 'external') {
    return <a href={target.href} target="_blank" rel="noopener noreferrer" title={target.href}>{children} <span className="cmt-host">({target.host})</span></a>;
  }
  return <code title="Not a link this browser can open">{safePrefix(nav.value, 200)}</code>;
}

function LocalConversationLink({ id, label }: { id: string; label: string }) {
  const target = safeNavigation(`/c/${encodeURIComponent(id)}`, true);
  return target?.kind === 'internal' ? <CoordinatorConversationLink to={target.to}>{label}</CoordinatorConversationLink> : <code>{id}</code>;
}

// ---------------------------------------------------------------------------
// Cards
// ---------------------------------------------------------------------------

function InspectCard({ view, resultText }: { view: InspectView; resultText: string }) {
  if (view.state !== 'pending') {
    return (
      <div className="coordinator-result-card cmt-card" data-coordinator-tool="inspect_task_proposal">
        <div className="coordinator-result-heading cmt-heading">
          <strong>{view.state === 'withheld' ? 'Plan withheld' : 'Not waiting on a plan'}</strong>
          <Badge tone="warn">{view.state}</Badge>
        </div>
        {view.reason && <Row label="Reason"><span className="cmt-text">{clip(view.reason, 400)}</span></Row>}
        {view.conversationState && <Row label="State"><span className="cmt-text">{view.conversationState}</span></Row>}
        <PeerRow peer={view.peer} />
        <IdList rows={[['Conversation', view.productConversationId], ['Peer instance', view.peer?.full]]} />
        <RawResult text={resultText} />
      </div>
    );
  }
  const decisions = view.decisions;
  return (
    <div className="coordinator-result-card cmt-card" data-coordinator-tool="inspect_task_proposal">
      <div className="coordinator-result-heading cmt-heading">
        <strong className="cmt-title">{view.title}</strong>
        {view.priority && <Badge tone="neutral">{priorityLabel(view.priority)}</Badge>}
        <Badge tone="ok">pending</Badge>
      </div>
      {view.taskFile && <Row label="Task file"><code>{view.taskFile}</code></Row>}
      <PeerRow peer={view.peer} />
      {view.planKind && <Row label="Kind"><span className="cmt-text">{view.planKind.replace(/_/g, ' ')}</span></Row>}
      {decisions && (
        <Row label="Decisions">
          <span className="cmt-text">
            {decisions.available
              ? decisions.approveBlockedReason
                ? `Reject or request changes; approval blocked: ${clip(decisions.approveBlockedReason, 200)}`
                : 'Approve, reject or request changes'
              : `None available: ${clip(decisions.unavailableReason ?? 'unavailable', 200)}`}
          </span>
        </Row>
      )}
      {!view.guard && <p className="coordinator-result-note">No proposal guard: this plan cannot be decided natively; ask the agent to propose again.</p>}
      <Disclosure summary="Reviewed plan"><pre className="cmt-pre">{view.body}</pre></Disclosure>
      {view.guard && (
        <Disclosure summary="Guard">
          <dl className="cmt-ids">
            <div><dt>body_sha256</dt><dd><code>{view.guard.bodySha256}</code></dd></div>
            <div><dt>assistant_message_id</dt><dd><code>{view.guard.assistantMessageId}</code></dd></div>
            <div><dt>tool_use_id</dt><dd><code>{view.guard.toolUseId}</code></dd></div>
          </dl>
        </Disclosure>
      )}
      <IdList rows={[['Conversation', view.productConversationId], ['Peer instance', view.peer?.full]]} />
      <RawResult text={resultText} />
    </div>
  );
}

function DecideCard({ view, input, resultText }: { view: DecideView; input: Record<string, unknown>; resultText: string }) {
  const guard = input['guard'];
  const feedback = view.feedback;
  return (
    <div className={`coordinator-result-card cmt-card cmt-${view.tone}`} data-coordinator-tool="decide_task_proposal">
      <div className="coordinator-result-heading cmt-heading">
        <strong>{view.decisionLabel}</strong>
        <Badge tone={view.tone}>{view.outcomeLabel}</Badge>
      </div>
      {view.productConversationId && (
        <Row label="Conversation">
          {view.peer
            ? <code title={view.productConversationId}>{shortId(view.productConversationId)}</code>
            : <LocalConversationLink id={view.productConversationId} label={shortId(view.productConversationId)} />}
        </Row>
      )}
      <PeerRow peer={view.peer} />
      {view.detail && <Row label="Detail"><span className="cmt-text">{clip(view.detail, 400)}</span></Row>}
      {feedback && <Row label="Feedback"><span className="cmt-text cmt-quote">{clip(feedback, 600)}</span></Row>}
      <p className="coordinator-result-note">
        {view.outcome === 'applied'
          ? 'Recorded as a decision by a Coordinator, not by the user.'
          : view.outcome === 'replayed'
            ? 'Replay of an earlier call by a Coordinator; nothing was redone.'
            : 'No decision was recorded by this call.'}
      </p>
      <Disclosure summary="Guard and IDs">
        {isGuardLike(guard) && (
          <dl className="cmt-ids">
            <div><dt>body_sha256</dt><dd><code>{String(guard['body_sha256'])}</code></dd></div>
            <div><dt>assistant_message_id</dt><dd><code>{String(guard['occurrence']['assistant_message_id'])}</code></dd></div>
            <div><dt>tool_use_id</dt><dd><code>{String(guard['occurrence']['tool_use_id'])}</code></dd></div>
          </dl>
        )}
        <dl className="cmt-ids">
          {view.productConversationId && <div><dt>conversation</dt><dd><code>{view.productConversationId}</code></dd></div>}
          {view.peer && <div><dt>peer</dt><dd><code>{view.peer.full}</code></dd></div>}
        </dl>
      </Disclosure>
      <RawResult text={resultText} />
    </div>
  );
}

function isGuardLike(value: unknown): value is { body_sha256: unknown; occurrence: { assistant_message_id: unknown; tool_use_id: unknown } } {
  if (!value || typeof value !== 'object') return false;
  const occurrence = (value as Record<string, unknown>)['occurrence'];
  return !!occurrence && typeof occurrence === 'object';
}

function RemoteSendCard({ view, resultText }: { view: SendView; resultText: string }) {
  const remote = view.remote!;
  const tone: Tone = view.outcome === 'rejected' ? 'bad' : 'ok';
  return (
    <div className={`coordinator-result-card cmt-card coordinator-send-${view.outcome}`} data-coordinator-tool="send_conversation_message">
      <div className="coordinator-result-heading cmt-heading">
        <strong>{sendOutcomeLabel(view)}</strong>
        <Badge tone={tone}>{view.outcome === 'rejected' ? 'rejected' : 'accepted'}</Badge>
      </div>
      <Row label="Recipient">
        {remote.stableNavigation
          ? <PeerNavigation nav={remote.stableNavigation}>{view.recipient}</PeerNavigation>
          : <span className="cmt-text">{view.recipient}</span>}
      </Row>
      <PeerRow peer={view.peer} />
      {view.preview && <Row label="Message"><span className="cmt-text cmt-quote">{view.preview}</span></Row>}
      {remote.messageNavigation && <Row label="Message link"><PeerNavigation nav={remote.messageNavigation}>Open accepted message</PeerNavigation></Row>}
      {remote.transcriptNavigation && <Row label="Transcript"><PeerNavigation nav={remote.transcriptNavigation}>Open receiving transcript</PeerNavigation></Row>}
      {view.outcome !== 'rejected' && <p className="coordinator-result-note">Accepted by Phoenix; recipient understanding or completion is not implied.{view.duplicate ? ' This repeated an earlier send; nothing was delivered twice.' : ''}</p>}
      {view.outcome === 'rejected' && <p className="coordinator-result-error">{remote.rejectionCode ? `${remote.rejectionCode}: ` : ''}{clip(remote.rejectionMessage ?? 'Message rejected', 400)}</p>}
      <IdList rows={[
        ['Peer instance', view.peer?.full ?? remote.destinationInstanceId],
        ['Operation', remote.operationId],
        ['Target', remote.targetId && `${remote.targetKind ?? 'target'}: ${remote.targetId}`],
        ['Admitted message', remote.admittedMessageId],
        ['Accepting transcript', remote.acceptingTranscript],
        ['Conversation', remote.stableConversationId],
      ]} />
      <RawResult text={resultText} />
    </div>
  );
}

function AnswerCard({ view, resultText }: { view: AnswerView; resultText: string }) {
  const shown = view.questions.slice(0, 6);
  const notes = view.questions.filter((question) => question.note);
  return (
    <div className={`coordinator-result-card cmt-card cmt-${view.tone}`} data-coordinator-tool="answer_conversation_question">
      <div className="coordinator-result-heading cmt-heading">
        <strong>{view.outcomeLabel}</strong>
        <Badge tone={view.tone}>{view.questions.length} {view.questions.length === 1 ? 'question' : 'questions'}</Badge>
      </div>
      <PeerRow peer={view.peer} />
      {view.detail && <Row label="Detail"><span className="cmt-text">{clip(view.detail, 400)}</span></Row>}
      {shown.length > 0 && (
        <ul className="cmt-qa">
          {shown.map((question) => (
            <li key={question.question}>
              <span className="cmt-text">{clip(question.question, 300)}</span>
              <strong className="cmt-text">{clip(question.answer, 300)}</strong>
            </li>
          ))}
        </ul>
      )}
      {view.questions.length > shown.length && <p className="coordinator-result-note">+{view.questions.length - shown.length} more</p>}
      {notes.length > 0 && (
        <Disclosure summary="Notes">
          <ul className="cmt-qa">{notes.map((question) => <li key={question.question}><span className="cmt-text">{clip(question.question, 200)}</span><span className="cmt-text">{clip(question.note ?? '', 600)}</span></li>)}</ul>
        </Disclosure>
      )}
      <RawResult text={resultText} />
    </div>
  );
}

function subscriptionTone(state: string): Tone {
  return state === 'active' ? 'ok' : state === 'failed_gap' || state === 'revoked' ? 'bad' : 'neutral';
}

function SubscriptionRowView({ row }: { row: RemoteSubscriptionRow }) {
  return (
    <li className="cmt-subscription">
      <code title={row.productConversationId}>{shortId(row.productConversationId)}</code>
      <Badge tone={subscriptionTone(row.state)}>{row.state.replace(/_/g, ' ')}</Badge>
      {row.eventProfile && <span className="cmt-text" title={row.eventProfile === 'terminal_and_waits_v2' ? 'Reports completion, failure, cancellation and waits' : 'Reports completion, failure and cancellation only'}>{row.eventProfile}</span>}
      {row.enrolled === false && <span className="cmt-text">not enrolled</span>}
      {row.pendingUnsubscribe && <span className="cmt-text">unsubscribe pending</span>}
      <IdList rows={[['Conversation', row.productConversationId], ['Peer instance', row.instanceId], ['Subscription', row.subscriptionId], ['Admitted cursor', row.admittedCursor]]} />
    </li>
  );
}

function RemoteWatchCard({ view, resultText }: { view: Exclude<WatchView, { shape: 'local_list' | 'local_unwatch' }>; resultText: string }) {
  switch (view.shape) {
    case 'remote_subscription':
      return (
        <div className="coordinator-result-card cmt-card" data-coordinator-tool="watch_conversation">
          <div className="coordinator-result-heading cmt-heading"><strong>Watching</strong></div>
          <PeerRow peer={view.peer} />
          <ul className="cmt-subscriptions"><SubscriptionRowView row={view.row} /></ul>
          {view.row.snapshotState && <Row label="Now"><span className="cmt-text">{view.row.snapshotState}</span></Row>}
          <p className="coordinator-result-note">No historical events are replayed.</p>
          <RawResult text={resultText} />
        </div>
      );
    case 'remote_unwatch':
      return (
        <div className={`coordinator-result-card cmt-card ${view.remoteConfirmed ? 'cmt-ok' : 'cmt-warn'}`} data-coordinator-tool="unwatch_conversation">
          <div className="coordinator-result-heading cmt-heading">
            <strong>{view.remoteConfirmed ? 'Watch ended' : view.localStopped ? 'Stopped locally' : 'Watch not stopped'}</strong>
            <Badge tone={view.remoteConfirmed ? 'ok' : 'warn'}>{view.remoteConfirmed ? 'remote confirmed' : 'remote not confirmed'}</Badge>
          </div>
          <PeerRow peer={view.peer} />
          <Row label="Conversation"><code title={view.productConversationId}>{shortId(view.productConversationId)}</code></Row>
          {!view.remoteConfirmed && <p className="coordinator-result-note">The peer has not confirmed the unsubscribe; it may still send events until it does.</p>}
          <IdList rows={[['Conversation', view.productConversationId], ['Peer instance', view.instanceId], ['Subscription', view.subscriptionId]]} />
          <RawResult text={resultText} />
        </div>
      );
    case 'remote_list':
      return (
        <div className="coordinator-result-card cmt-card" data-coordinator-tool="list_watched_conversations">
          <div className="coordinator-result-heading cmt-heading">
            <strong>{view.rows.length === 0 ? 'No watches on this peer' : 'Watching'}</strong>
            <Badge tone="neutral">{view.rows.length}{view.hasMore ? '+' : ''}</Badge>
          </div>
          <PeerRow peer={view.peer} />
          {view.rows.length > 0 && <ul className="cmt-subscriptions">{view.rows.map((row) => <SubscriptionRowView key={row.subscriptionId ?? row.productConversationId} row={row} />)}</ul>}
          {view.hasMore && <p className="coordinator-result-note">More pages exist{view.nextCursor ? <> — next cursor <code>{view.nextCursor}</code></> : ''}.</p>}
          <p className="coordinator-result-note">Locally retained subscriptions, not a live snapshot from the peer.</p>
          <RawResult text={resultText} />
        </div>
      );
  }
}

function ActionCard({ view, resultText }: { view: ActionView; resultText: string }) {
  const link = view.linkConversationId;
  return (
    <div className={`coordinator-result-card cmt-card cmt-${view.tone}`} data-coordinator-tool={view.tool}>
      <div className="coordinator-result-heading cmt-heading">
        <strong>{view.heading}</strong>
        <Badge tone={view.tone}>{view.statusLabel}</Badge>
      </div>
      <PeerRow peer={view.peer} />
      {view.rows.map((row) => (
        <Row key={row.label} label={row.label}>
          {row.mono ? <code title={row.value}>{row.value}</code> : <span className="cmt-text">{row.value}</span>}
        </Row>
      ))}
      {link && <Row label="Link"><LocalConversationLink id={link} label={view.linkLabel} /></Row>}
      {view.note && <p className="coordinator-result-note">{view.note}</p>}
      {view.error && <p className="coordinator-result-error">{clip(view.error, 400)}</p>}
      <RawResult text={resultText} />
    </div>
  );
}

/** Renders the structured card for a parsed conversation-management result. */
export function CoordinatorToolViewCard({ view, input, resultText }: { view: CoordinatorToolView; input: Record<string, unknown>; resultText: string }) {
  switch (view.kind) {
    case 'inspect': return <InspectCard view={view} resultText={resultText} />;
    case 'decide': return <DecideCard view={view} input={input} resultText={resultText} />;
    case 'send': return view.local ? <SendConversationMessageView response={view.local} /> : <RemoteSendCard view={view} resultText={resultText} />;
    case 'answer': return <AnswerCard view={view} resultText={resultText} />;
    case 'action': return <ActionCard view={view} resultText={resultText} />;
    case 'watch':
      if (view.shape === 'local_unwatch') return <UnwatchResultView response={view.outcome} />;
      if (view.shape === 'local_list') return <WatchingResultView response={view.watches} />;
      return <RemoteWatchCard view={view} resultText={resultText} />;
  }
}
