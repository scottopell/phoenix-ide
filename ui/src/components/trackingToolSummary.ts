// Pure plain-language summaries of Ember's `tracking` tool calls.
//
// Wire shapes come from `coordinator_tools/tracking.rs` (input: `{request:
// {op, …}}`) and `phoenix-db/src/coordinator_tracking.rs` (results). Every
// field read here is tolerant: stored tracking text is untrusted data and a
// result can be absent, cleared, or from a different server version, so each
// accessor degrades to "unknown" instead of throwing.

import type { ContentBlock, Message, ToolResultContent } from '../api';
import { safePrefix } from '../utils/textBounds';

export type TrackingOp =
  | 'coverage'
  | 'list'
  | 'read'
  | 'record'
  | 'update'
  | 'append_evidence'
  | 'retire'
  | 'reopen';

const TRACKING_OPS: ReadonlySet<string> = new Set<TrackingOp>([
  'coverage', 'list', 'read', 'record', 'update', 'append_evidence', 'retire', 'reopen',
]);

export type TrackingTone = 'ok' | 'attention' | 'error' | 'pending';
export type TrackingKind = 'requested_work' | 'bookmark';

export interface TrackingLabeledText {
  label: string;
  text: string;
}

export interface TrackingEvidenceRow {
  ordinal: number | null;
  quotation: string;
  source: string;
}

export interface TrackingListRow {
  id: string;
  title: string;
  kindLabel: string;
  status: string;
}

export interface TrackingSummary {
  op: TrackingOp | null;
  /** One-line "verb · item · outcome" used by the card header, compact strip and find-in-conversation. */
  line: string;
  itemId: string | null;
  /** Item title when known (input, result or sibling-call hint); null otherwise. */
  title: string | null;
  kind: TrackingKind | null;
  kindLabel: string | null;
  tone: TrackingTone;
  needsReview: boolean;
  /** Present when the call failed; `summary` is plain language, `raw` the untouched server text. */
  error: { summary: string; raw: string } | null;
  notes: TrackingLabeledText[];
  evidence: TrackingEvidenceRow[];
  references: string[];
  revisions: TrackingLabeledText[];
  provenance: string[];
  rows: TrackingListRow[];
  facts: TrackingLabeledText[];
}

export interface TrackingCallInput {
  input: Record<string, unknown>;
  resultText: string;
  isError: boolean;
  hasResult: boolean;
  titleHints?: ReadonlyMap<string, string> | undefined;
}

type Rec = Record<string, unknown>;

function asRec(value: unknown): Rec | null {
  return value && typeof value === 'object' && !Array.isArray(value) ? value as Rec : null;
}

function asStr(value: unknown): string | null {
  return typeof value === 'string' ? value : null;
}

function asInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function asArr(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

function flat(text: string, max: number): string {
  const collapsed = text.replace(/\s+/g, ' ').trim();
  return collapsed.length > max ? `${safePrefix(collapsed, max - 1)}…` : collapsed;
}

function parseJsonRecord(text: string): Rec | null {
  if (!text) return null;
  try {
    return asRec(JSON.parse(text));
  } catch {
    return null;
  }
}

function shortId(id: string): string {
  return `item ${safePrefix(id, 8)}`;
}

function kindOf(value: unknown): TrackingKind | null {
  return value === 'requested_work' || value === 'bookmark' ? value : null;
}

function kindLabelOf(kind: TrackingKind | null): string | null {
  if (kind === 'requested_work') return 'Requested work';
  if (kind === 'bookmark') return 'Bookmark';
  return null;
}

/** Unwrap `{request: {...}}`; tolerate an already-unwrapped operation. */
export function trackingRequest(input: Rec): Rec {
  return asRec(input['request']) ?? input;
}

export function trackingOpOf(input: Rec): TrackingOp | null {
  const op = asStr(trackingRequest(input)['op']);
  return op !== null && TRACKING_OPS.has(op) ? op as TrackingOp : null;
}

const KNOWN_ERRORS: ReadonlyArray<readonly [RegExp, string]> = [
  [/revision conflict/i, 'Revision conflict — reread needed'],
  [/already retired/i, 'Already retired — read the retained reason'],
  [/retired item requires explicit reopen/i, 'Item is retired — reopen it first'],
  [/item not found/i, 'Item not found'],
  [/call identity reused with changed intent/i, 'Retry rejected — same call, changed request'],
  [/blank or oversized text/i, 'Text is blank or too long'],
  [/exceeds \d+ serialized json bytes/i, 'Saved text is too large'],
  [/at most 16/i, 'Too many references or evidence entries'],
  [/durability is unclassified/i, 'Outcome uncertain — reread before retrying'],
  [/runtime admission closed/i, 'Runtime not accepting writes'],
  [/singleton owner mismatch/i, 'Tracking belongs to another Coordinator'],
  [/unknown field|missing field|invalid type|unknown variant|invalid value/i, 'Invalid tracking request'],
];

export function plainTrackingError(raw: string): string {
  for (const [pattern, summary] of KNOWN_ERRORS) {
    if (pattern.test(raw)) return summary;
  }
  const firstLine = raw.split('\n').find((line) => line.trim().length > 0) ?? '';
  const stripped = firstLine.replace(/^\s*(Serialization error:\s*)?(Tracking:\s*)?/i, '');
  return stripped ? `Tracking failed — ${flat(stripped, 80)}` : 'Tracking failed';
}

const PENDING_VERB: Record<TrackingOp, string> = {
  coverage: 'Checking tracking coverage',
  list: 'Listing tracking items',
  read: 'Reading tracking item',
  record: 'Recording tracking item',
  update: 'Updating tracking item',
  append_evidence: 'Appending tracking evidence',
  retire: 'Retiring tracking item',
  reopen: 'Reopening tracking item',
};

const DONE_VERB: Record<TrackingOp, string> = {
  coverage: 'Checked tracking coverage',
  list: 'Listed tracking items',
  read: 'Read tracking item',
  record: 'Recorded tracking item',
  update: 'Updated tracking item',
  append_evidence: 'Appended tracking evidence',
  retire: 'Retired tracking item',
  reopen: 'Reopened tracking item',
};

const FAILED_VERB: Record<TrackingOp, string> = {
  coverage: 'Coverage check failed',
  list: 'List failed',
  read: 'Read failed',
  record: 'Record failed',
  update: 'Update failed',
  append_evidence: 'Append evidence failed',
  retire: 'Retire failed',
  reopen: 'Reopen failed',
};

function referenceText(value: unknown): string | null {
  const ref = asRec(value);
  if (!ref) return null;
  switch (ref['kind']) {
    case 'conversation':
      return `conversation ${asStr(ref['product_id']) ?? '?'} · instance ${asStr(ref['instance_id']) ?? '?'}`;
    case 'message':
      return `message ${asStr(ref['message_id']) ?? '?'} · transcript ${asStr(ref['transcript_id']) ?? '?'} · instance ${asStr(ref['instance_id']) ?? '?'}`;
    case 'pull_request':
      return `PR ${asStr(ref['repository']) ?? '?'}#${asInt(ref['pr_number']) ?? '?'}`;
    default:
      return null;
  }
}

function referenceTexts(values: unknown): string[] {
  return asArr(values).map(referenceText).filter((text): text is string => text !== null);
}

function evidenceRow(ordinal: number | null, value: unknown): TrackingEvidenceRow | null {
  const ev = asRec(value);
  const quotation = ev ? asStr(ev['quotation']) : null;
  if (!ev || quotation === null) return null;
  return {
    ordinal,
    quotation,
    source: `message ${asStr(ev['message_id']) ?? '?'} · transcript ${asStr(ev['transcript_id']) ?? '?'} · instance ${asStr(ev['instance_id']) ?? '?'}`,
  };
}

function inputEvidenceRows(values: unknown[]): TrackingEvidenceRow[] {
  const rows: TrackingEvidenceRow[] = [];
  for (const value of values) {
    const row = evidenceRow(null, value);
    if (row) rows.push(row);
  }
  return rows;
}

/** Result evidence is `[ordinal, {…}]` tuples (Rust `Vec<(i64, TrackingEvidence)>`). */
function resultEvidenceRows(values: unknown[]): TrackingEvidenceRow[] {
  const rows: TrackingEvidenceRow[] = [];
  for (const value of values) {
    const row = Array.isArray(value)
      ? evidenceRow(asInt(value[0]), value[1])
      : evidenceRow(asInt(asRec(value)?.['ordinal']), value);
    if (row) rows.push(row);
  }
  return rows;
}

function scalarText(rec: Rec): string {
  return Object.entries(rec)
    .filter(([, v]) => typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean')
    .map(([k, v]) => `${k.replace(/_/g, ' ')} ${String(v)}`)
    .join(' · ');
}

function emptySummary(op: TrackingOp | null): TrackingSummary {
  return {
    op,
    line: '',
    itemId: null,
    title: null,
    kind: null,
    kindLabel: null,
    tone: 'ok',
    needsReview: false,
    error: null,
    notes: [],
    evidence: [],
    references: [],
    revisions: [],
    provenance: [],
    rows: [],
    facts: [],
  };
}

function composeLine(parts: ReadonlyArray<string | null | undefined | false>): string {
  return parts.filter((part): part is string => typeof part === 'string' && part.length > 0).join(' · ');
}

function addNote(summary: TrackingSummary, label: string, text: string | null): void {
  if (text !== null && text.trim().length > 0) summary.notes.push({ label, text });
}

function addRevision(summary: TrackingSummary, label: string, value: number | string | null): void {
  if (value !== null) summary.revisions.push({ label, text: String(value) });
}

function applyReadResult(summary: TrackingSummary, result: Rec): string[] {
  const item = asRec(result['item']);
  const outcome: string[] = [];
  if (item) {
    summary.itemId = asStr(item['id']) ?? summary.itemId;
    const title = asStr(item['title']);
    if (title && title.trim()) summary.title = flat(title, 160);
    summary.kind = kindOf(item['kind']);
    addNote(summary, 'Note', asStr(item['note']));
    const revision = asInt(item['revision']);
    if (revision !== null) outcome.push(`rev ${revision}`);
    addRevision(summary, 'Item revision', revision);
    const disposition = asRec(item['disposition']);
    const state = asStr(disposition?.['state']);
    if (state && state !== 'tracking') {
      outcome.push(state);
      addNote(summary, 'Retirement reason', asStr(disposition?.['reason']));
    }
    const resumption = asRec(item['resumption']);
    const resumptionState = asStr(resumption?.['state']);
    if (resumptionState === 'review_required') {
      summary.needsReview = true;
      outcome.push('new evidence to review');
      addNote(summary, 'Historical note (needs review)', asStr(resumption?.['historical_note']));
      addRevision(summary, 'Latest evidence ordinal', asInt(resumption?.['latest_evidence_ordinal']));
      addRevision(summary, 'Reviewed evidence ordinal', asInt(resumption?.['reviewed_evidence_ordinal']));
    } else if (resumptionState === 'reviewed') {
      addNote(summary, 'Resumption', asStr(resumption?.['resumption']));
      addRevision(summary, 'Reviewed evidence ordinal', asInt(resumption?.['reviewed_evidence_ordinal']));
    }
  }
  addRevision(summary, 'Registry revision', asInt(result['registry_revision']));
  addRevision(summary, 'Next evidence ordinal', asInt(result['next_evidence_ordinal']));
  summary.evidence = resultEvidenceRows(asArr(result['evidence']));
  summary.references = referenceTexts(result['references']);
  for (const entry of asArr(result['retirement_history'])) {
    const record = asRec(entry);
    if (!record) continue;
    addNote(
      summary,
      `Retired · rev ${asInt(record['item_revision']) ?? '?'} · ${asStr(record['disposition']) ?? '?'}`,
      asStr(record['reason']),
    );
  }
  const availability = asStr(result['page_source_availability']);
  if (availability) summary.provenance.push(`sources: ${availability.replace(/_/g, ' ')}`);
  const ember = asRec(result['recorded_by_ember']);
  if (ember) summary.provenance.push(`recorded by Ember · ${scalarText(ember)}`);
  const scanner = asRec(result['recorded_by_scanner']);
  if (scanner) summary.provenance.push(`recorded by scanner · ${scalarText(scanner)}`);
  for (const entry of asArr(result['page_scanner_evidence_provenance'])) {
    const record = asRec(entry);
    if (record) summary.provenance.push(`scanner evidence · ${scalarText(record)}`);
  }
  return outcome;
}

function applyListResult(summary: TrackingSummary, result: Rec): string[] {
  const outcome: string[] = [];
  const active = asInt(result['active_count']);
  const review = asInt(result['review_required_count']);
  if (active !== null) outcome.push(`${active} active`);
  if (review !== null && review > 0) {
    outcome.push(`${review} need review`);
    summary.needsReview = true;
  }
  if (result['has_more'] === true) outcome.push('more');
  addRevision(summary, 'Registry revision', asInt(result['registry_revision']));
  for (const entry of asArr(result['items'])) {
    const row = asRec(entry);
    const id = asStr(row?.['id']);
    if (!row || id === null) continue;
    const rev = asInt(row['revision']);
    summary.rows.push({
      id,
      title: flat(asStr(row['title']) ?? shortId(id), 160),
      kindLabel: kindLabelOf(kindOf(row['kind'])) ?? 'Item',
      status: composeLine([asStr(row['disposition']) ?? 'tracking', rev !== null && `rev ${rev}`, row['review_required'] === true && 'needs review']),
    });
  }
  const omitted = asInt(result['omitted_count']);
  if (omitted !== null && omitted > 0) summary.facts.push({ label: 'Omitted', text: String(omitted) });
  return outcome;
}

function applyCoverageResult(summary: TrackingSummary, result: Rec): string[] {
  const stats = asRec(result['summary']);
  if (!stats) return [];
  const blocker = asStr(stats['blocker']);
  const pending = (asInt(stats['pending_live_members']) ?? 0)
    + (asInt(stats['pending_historical_members']) ?? 0)
    + (asInt(stats['generation_stale_members']) ?? 0);
  const outcome = [blocker ? blocker.replace(/_/g, ' ') : 'no blockers', pending > 0 ? `${pending} pending` : 'all covered'];
  if (result['has_more'] === true) outcome.push('more');
  const enrolled = asInt(stats['enrolled_members']);
  if (enrolled !== null) summary.facts.push({ label: 'Enrolled members', text: String(enrolled) });
  for (const [key, label] of [
    ['pending_live_members', 'Pending live'],
    ['pending_historical_members', 'Pending historical'],
    ['generation_stale_members', 'Stale generation'],
  ] as const) {
    const value = asInt(stats[key]);
    if (value !== null) summary.facts.push({ label, text: String(value) });
  }
  if (blocker) {
    summary.tone = 'attention';
    summary.facts.push({ label: 'Blocker', text: blocker.replace(/_/g, ' ') });
  }
  return outcome;
}

function applyReceipt(summary: TrackingSummary, result: Rec): string | null {
  summary.itemId = asStr(result['item_id']) ?? summary.itemId;
  addRevision(summary, 'Item revision', asInt(result['item_revision']));
  addRevision(summary, 'Registry revision', asInt(result['registry_revision']));
  return asStr(result['outcome']);
}

/**
 * Summarize one `tracking` call. Never throws: an unknown op, partial JSON, a
 * cleared result, or a wrong-typed field all degrade to a generic summary.
 */
export function summarizeTrackingCall(call: TrackingCallInput): TrackingSummary {
  const req = trackingRequest(call.input);
  const op = trackingOpOf(call.input);
  const summary = emptySummary(op);
  const record = asRec(req['record']);
  const source = op === 'record' ? record : req;

  summary.itemId = asStr(req['id']);
  const inputTitle = asStr(source?.['title']);
  if (inputTitle && inputTitle.trim()) summary.title = flat(inputTitle, 160);
  summary.kind = kindOf(source?.['kind']);
  if (op === 'record' || op === 'update') {
    addNote(summary, 'Note', asStr(source?.['note']));
    addNote(summary, 'Resumption', asStr(source?.['resumption']));
    summary.references = referenceTexts(source?.['references']);
  }
  if (op === 'retire') {
    addNote(summary, 'Retirement reason', asStr(req['reason']));
  }
  if (op === 'record' || op === 'append_evidence' || op === 'reopen') {
    summary.evidence = inputEvidenceRows(asArr(source?.['evidence']));
  }
  const expected = asInt(req['expected_revision']);
  if (expected !== null) addRevision(summary, 'Expected revision', expected);

  const parsed = call.hasResult && !call.isError ? parseJsonRecord(call.resultText) : null;
  const outcome: string[] = [];
  let receiptOutcome: string | null = null;
  if (parsed) {
    switch (op) {
      case 'read': outcome.push(...applyReadResult(summary, parsed)); break;
      case 'list': outcome.push(...applyListResult(summary, parsed)); break;
      case 'coverage': outcome.push(...applyCoverageResult(summary, parsed)); break;
      case 'record':
      case 'update':
      case 'append_evidence':
      case 'retire':
      case 'reopen':
        receiptOutcome = applyReceipt(summary, parsed);
        break;
      case null: break;
      default: op satisfies never;
    }
  }

  const hintedTitle = summary.itemId !== null ? call.titleHints?.get(summary.itemId) ?? null : null;
  if (summary.title === null && hintedTitle) summary.title = flat(hintedTitle, 160);
  summary.kindLabel = kindLabelOf(summary.kind);
  const itemLabel = op === 'list' || op === 'coverage' || op === null
    ? null
    : summary.title !== null
      ? flat(summary.title, 80)
      : summary.itemId !== null ? shortId(summary.itemId) : null;

  if (op === 'retire' && call.hasResult && !call.isError) {
    const disposition = asStr(req['disposition']);
    if (disposition) outcome.push(disposition);
  }
  if (receiptOutcome) {
    outcome.push(receiptOutcome);
  } else if (!call.isError && call.hasResult && parsed === null && op !== null) {
    outcome.push('result unavailable');
  }

  if (!call.hasResult) {
    summary.tone = 'pending';
    summary.line = composeLine([
      op ? PENDING_VERB[op] : 'Tracking call',
      itemLabel,
      op === 'record' && summary.kindLabel,
    ]);
    return summary;
  }

  if (call.isError) {
    summary.tone = 'error';
    summary.error = { summary: plainTrackingError(call.resultText), raw: call.resultText };
    summary.line = composeLine([op ? FAILED_VERB[op] : 'Tracking failed', itemLabel, summary.error.summary]);
    return summary;
  }

  if (summary.needsReview) summary.tone = 'attention';
  if (op === null) {
    const opName = asStr(req['op']);
    summary.line = composeLine(['Tracking call', opName ? flat(opName, 40) : null]);
    return summary;
  }
  summary.line = composeLine([
    DONE_VERB[op],
    itemLabel,
    op === 'record' && summary.kindLabel,
    ...outcome,
  ]);
  return summary;
}

// ---- Searchable visible content ------------------------------------------

export interface TrackingVisibleFragment {
  id: string;
  text: string;
}

/**
 * Dynamic text the expanded card renders outside collapsed disclosures (the
 * headline is indexed separately as the tool-use input). The card and the
 * find-in-conversation projection both read this list so a match always lands
 * on visible text.
 */
export function trackingVisibleFragments(summary: TrackingSummary): TrackingVisibleFragment[] {
  const out: TrackingVisibleFragment[] = [];
  summary.facts.forEach((fact, i) => out.push({ id: `tracking-fact-${i}`, text: fact.text }));
  summary.notes.forEach((note, i) => out.push({ id: `tracking-note-${i}`, text: note.text }));
  summary.rows.forEach((row, i) => {
    out.push({ id: `tracking-row-${i}-title`, text: row.title });
    out.push({ id: `tracking-row-${i}-meta`, text: `${row.kindLabel} · ${row.status}` });
  });
  return out;
}

// ---- Title hints --------------------------------------------------------

export interface TrackingCallRef {
  input: Rec;
  resultText: string;
  isError: boolean;
  hasResult: boolean;
}

function nonBlank(value: string | null): value is string {
  return value !== null && value.trim().length > 0;
}

/**
 * id → title map from tracking calls that reveal titles. Only `read`/`list`
 * results and successful `record`/`update` inputs carry one; `retire`,
 * `reopen` and `append_evidence` borrow from these.
 */
export function collectTrackingTitleHints(calls: Iterable<TrackingCallRef>): Map<string, string> {
  const hints = new Map<string, string>();
  for (const call of calls) {
    if (call.isError || !call.hasResult) continue;
    const req = trackingRequest(call.input);
    const op = trackingOpOf(call.input);
    const parsed = parseJsonRecord(call.resultText);
    if (!parsed) continue;
    if (op === 'read') {
      const item = asRec(parsed['item']);
      const id = asStr(item?.['id']);
      const title = asStr(item?.['title']);
      if (id && nonBlank(title)) hints.set(id, title);
    } else if (op === 'list') {
      for (const entry of asArr(parsed['items'])) {
        const row = asRec(entry);
        const id = asStr(row?.['id']);
        const title = asStr(row?.['title']);
        if (id && nonBlank(title)) hints.set(id, title);
      }
    } else if (op === 'record') {
      const id = asStr(parsed['item_id']);
      const title = asStr(asRec(req['record'])?.['title']);
      if (id && nonBlank(title)) hints.set(id, title);
    } else if (op === 'update') {
      const id = asStr(req['id']);
      const title = asStr(req['title']);
      if (id && nonBlank(title)) hints.set(id, title);
    }
  }
  return hints;
}

export interface TrackingHintSource {
  message: Message;
  results: ReadonlyMap<string, Message>;
}

function resultTextOf(result: Message | undefined): { text: string; isError: boolean } {
  const content = result?.content as ToolResultContent | undefined;
  return {
    text: content?.content || content?.result || content?.error || '',
    isError: !!(content?.is_error || content?.error),
  };
}

export function trackingTitleHintsFor(sources: Iterable<TrackingHintSource>): Map<string, string> {
  const refs: TrackingCallRef[] = [];
  for (const source of sources) {
    const blocks = Array.isArray(source.message.content) ? source.message.content as ContentBlock[] : [];
    for (const block of blocks) {
      if (block.type !== 'tool_use' || block.name !== 'tracking') continue;
      const result = block.id ? source.results.get(block.id) : undefined;
      const { text, isError } = resultTextOf(result);
      refs.push({ input: block.input ?? {}, resultText: text, isError, hasResult: result !== undefined });
    }
  }
  return collectTrackingTitleHints(refs);
}

/** Summary for a `tracking` tool_use block paired with its (optional) result message. */
export function summarizeTrackingBlock(
  block: ContentBlock,
  result: Message | undefined,
  titleHints?: ReadonlyMap<string, string>,
): TrackingSummary {
  const { text, isError } = resultTextOf(result);
  return summarizeTrackingCall({
    input: block.input ?? {},
    resultText: text,
    isError,
    hasResult: result !== undefined,
    titleHints,
  });
}

// ---- Compact strip support ---------------------------------------------

export interface TrackingStripInfo {
  op: TrackingOp | null;
  tone: TrackingTone;
  /** Title (or short id) shown in group tooltips. */
  label: string;
  needsReview: boolean;
  /** Successful read-only lookup that may collapse into a group chip. */
  groupable: boolean;
}

export function trackingStripInfo(summary: TrackingSummary): TrackingStripInfo {
  const lookup = summary.op === 'read' || summary.op === 'list' || summary.op === 'coverage';
  const label = summary.title
    ?? (summary.itemId !== null ? shortId(summary.itemId) : summary.op === 'list' ? 'list' : summary.op === 'coverage' ? 'coverage' : 'call');
  return {
    op: summary.op,
    tone: summary.tone,
    label,
    needsReview: summary.needsReview,
    groupable: lookup && (summary.tone === 'ok' || summary.tone === 'attention'),
  };
}

export type TrackingStripEntry<T> =
  | { kind: 'item'; item: T; index: number }
  | { kind: 'group'; key: string; label: string; entries: Array<{ item: T; index: number }>; reviewCount: number };

/**
 * Collapse runs (≥2) of adjacent successful tracking lookups into one group.
 * Errors, pending calls, mutations and any other tool end a run, so a failed
 * or conflicting call is always rendered as its own card.
 */
export function groupTrackingLookups<T extends { tracking?: TrackingStripInfo | undefined }>(
  items: readonly T[],
  keyOf: (item: T) => string,
): Array<TrackingStripEntry<T>> {
  const out: Array<TrackingStripEntry<T>> = [];
  let run: Array<{ item: T; index: number }> = [];
  const flush = () => {
    const first = run[0];
    if (run.length >= 2 && first) {
      const allReads = run.every((entry) => entry.item.tracking?.op === 'read');
      out.push({
        kind: 'group',
        key: `tracking-group-${keyOf(first.item)}`,
        label: `${run.length} tracking ${allReads ? 'reads' : 'lookups'}`,
        entries: run,
        reviewCount: run.filter((entry) => entry.item.tracking?.needsReview).length,
      });
    } else {
      for (const entry of run) out.push({ kind: 'item', ...entry });
    }
    run = [];
  };
  items.forEach((item, index) => {
    if (item.tracking?.groupable) {
      run.push({ item, index });
      return;
    }
    flush();
    out.push({ kind: 'item', item, index });
  });
  flush();
  return out;
}
