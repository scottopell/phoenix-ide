import { describe, expect, it } from 'vitest';
import {
  collectTrackingTitleHints,
  groupTrackingLookups,
  plainTrackingError,
  summarizeTrackingCall,
  trackingStripInfo,
  type TrackingStripInfo,
} from './trackingToolSummary';
import {
  coverage, ITEM_ID, listPage, OTHER_ID, readDetail, receipt, REVISION_CONFLICT, trackingInput,
} from '../testFixtures/trackingTool';

const call = (request: Record<string, unknown>, result: unknown | undefined, opts: { isError?: boolean; hints?: Map<string, string> } = {}) => summarizeTrackingCall({
  input: trackingInput(request),
  resultText: result === undefined ? '' : typeof result === 'string' ? result : JSON.stringify(result),
  isError: opts.isError ?? false,
  hasResult: result !== undefined,
  titleHints: opts.hints,
});

describe('summarizeTrackingCall', () => {
  it('read: title comes from the result, never the bare id', () => {
    const s = call({ op: 'read', id: ITEM_ID, after_evidence_ordinal: 0 }, readDetail());
    expect(s.line).toBe('Read tracking item · Ship the tracking card · rev 4');
    expect(s.line).not.toContain(ITEM_ID);
    expect(s.title).toBe('Ship the tracking card');
    expect(s.kindLabel).toBe('Requested work');
    expect(s.tone).toBe('ok');
    expect(s.evidence).toEqual([{ ordinal: 2, quotation: 'please make tracking readable', source: 'message msg-9 · transcript tr-1 · instance inst-1' }]);
    expect(s.references).toContain('PR scottopell/phoenix-ide#1550');
    expect(s.provenance.join('\n')).toContain('scanner evidence');
    expect(s.notes.map((n) => n.label)).toEqual(['Note', 'Resumption']);
  });

  it('read: flags new evidence to review and retired state', () => {
    const review = call({ op: 'read', id: ITEM_ID }, readDetail({ reviewRequired: true }));
    expect(review.line).toBe('Read tracking item · Ship the tracking card · rev 4 · new evidence to review');
    expect(review.tone).toBe('attention');
    expect(review.needsReview).toBe(true);
    const retired = call({ op: 'read', id: ITEM_ID }, readDetail({ disposition: { state: 'dismissed', reason: 'no longer needed' } }));
    expect(retired.line).toContain('· dismissed');
    expect(retired.notes).toContainEqual({ label: 'Retirement reason', text: 'no longer needed' });
  });

  it('update / record / retire / reopen / append_evidence', () => {
    expect(call({ op: 'update', id: ITEM_ID, expected_revision: 4, kind: 'bookmark', title: 'Renamed item', note: 'n', resumption: 'r', reviewed_evidence_ordinal: 3, references: [] }, receipt()).line)
      .toBe('Updated tracking item · Renamed item · applied');
    const record = call({ op: 'record', record: { kind: 'bookmark', title: 'Ask about retention', note: 'why', resumption: '', references: [], evidence: [] } }, receipt());
    expect(record.line).toBe('Recorded tracking item · Ask about retention · Bookmark · applied');
    expect(record.kindLabel).toBe('Bookmark');
    expect(call({ op: 'record', record: { kind: 'requested_work', title: 'Do it', note: '', resumption: '', references: [], evidence: [] } }, receipt()).line)
      .toContain('· Requested work ·');
    const hints = new Map([[ITEM_ID, 'Ship the tracking card']]);
    const retire = call({ op: 'retire', id: ITEM_ID, expected_revision: 4, disposition: 'resolved', reason: 'shipped' }, receipt(), { hints });
    expect(retire.line).toBe('Retired tracking item · Ship the tracking card · resolved · applied');
    expect(retire.notes).toContainEqual({ label: 'Retirement reason', text: 'shipped' });
    expect(call({ op: 'reopen', id: ITEM_ID, expected_revision: 5, evidence: [] }, receipt(), { hints }).line)
      .toBe('Reopened tracking item · Ship the tracking card · applied');
    const append = call({ op: 'append_evidence', id: ITEM_ID, expected_revision: 4, evidence: [{ instance_id: 'i', transcript_id: 't', message_id: 'm', quotation: 'q' }] }, receipt(), { hints });
    expect(append.line).toBe('Appended tracking evidence · Ship the tracking card · applied');
    expect(append.evidence).toHaveLength(1);
  });

  it('falls back to a short id (not the full uuid) when no title is known', () => {
    const s = call({ op: 'retire', id: ITEM_ID, expected_revision: 4, disposition: 'dismissed', reason: 'x' }, receipt());
    expect(s.line).toBe('Retired tracking item · item 3f9a1c2e · dismissed · applied');
    expect(s.line).not.toContain(ITEM_ID);
  });

  it('shows replayed and unchanged outcomes as such', () => {
    const request = { op: 'append_evidence', id: ITEM_ID, expected_revision: 4, evidence: [] };
    expect(call(request, receipt('replayed')).line).toContain('· replayed');
    expect(call(request, receipt('unchanged')).line).toContain('· unchanged');
    expect(call(request, receipt('unchanged')).line).not.toContain('applied');
  });

  it('list and coverage', () => {
    const list = call({ op: 'list', include_retired: false }, listPage(true));
    expect(list.line).toBe('Listed tracking items · 5 active · 2 need review · more');
    expect(list.rows.map((r) => r.title)).toEqual(['Ship the tracking card', 'Ask about retention']);
    expect(call({ op: 'list' }, listPage()).line).not.toContain('more');
    expect(call({ op: 'coverage' }, coverage()).line).toBe('Checked tracking coverage · no blockers · all covered');
    const blocked = call({ op: 'coverage' }, coverage('route_unavailable'));
    expect(blocked.line).toBe('Checked tracking coverage · route unavailable · 3 pending');
    expect(blocked.tone).toBe('attention');
  });

  it('translates the revision conflict and keeps the raw error', () => {
    const s = call({ op: 'update', id: ITEM_ID, expected_revision: 3, kind: 'bookmark', title: 'T', note: '', resumption: '', reviewed_evidence_ordinal: 0, references: [] }, REVISION_CONFLICT, { isError: true });
    expect(s.line).toBe('Update failed · T · Revision conflict — reread needed');
    expect(s.tone).toBe('error');
    expect(s.error).toEqual({ summary: 'Revision conflict — reread needed', raw: REVISION_CONFLICT });
  });

  it('translates every known failure and degrades for unknown text', () => {
    const cases: Array<[string, string]> = [
      ['Serialization error: Tracking: already retired; read retained reason', 'Already retired — read the retained reason'],
      ['Serialization error: Tracking: retired item requires explicit reopen', 'Item is retired — reopen it first'],
      ['Serialization error: Tracking: item not found', 'Item not found'],
      ['Serialization error: Tracking: call identity reused with changed intent', 'Retry rejected — same call, changed request'],
      ['Serialization error: Tracking: blank or oversized text', 'Text is blank or too long'],
      ['Serialization error: Tracking: combined title/note/resumption/references exceeds 16384 serialized JSON bytes; shorten the saved text or references', 'Saved text is too large'],
      ['Serialization error: Tracking: at most 16 references', 'Too many references or evidence entries'],
      ['Tracking durability is unclassified', 'Outcome uncertain — reread before retrying'],
      ['Runtime admission closed', 'Runtime not accepting writes'],
      ['unknown field `bogus`, expected one of `op`', 'Invalid tracking request'],
      ['Serialization error: Tracking: something brand new', 'Tracking failed — something brand new'],
      ['', 'Tracking failed'],
    ];
    for (const [raw, summary] of cases) expect(plainTrackingError(raw)).toBe(summary);
  });

  it('is pending while the result has not landed', () => {
    const s = call({ op: 'read', id: ITEM_ID }, undefined);
    expect(s.tone).toBe('pending');
    expect(s.line).toBe('Reading tracking item · item 3f9a1c2e');
    expect(call({ op: 'update', id: ITEM_ID, expected_revision: 1, kind: 'bookmark', title: 'T', note: '', resumption: '', reviewed_evidence_ordinal: 0, references: [] }, undefined).line)
      .toBe('Updating tracking item · T');
  });

  it('degrades on cleared, malformed and unknown payloads without throwing', () => {
    expect(call({ op: 'read', id: ITEM_ID }, '').line).toBe('Read tracking item · item 3f9a1c2e · result unavailable');
    expect(call({ op: 'read', id: ITEM_ID }, '{not json').line).toContain('result unavailable');
    expect(call({ op: 'read', id: ITEM_ID }, '[1,2]').line).toContain('result unavailable');
    expect(call({ op: 'read', id: ITEM_ID }, { item: 'oops', evidence: 'oops', references: 7 }).line).toBe('Read tracking item · item 3f9a1c2e');
    expect(call({ op: 'read', id: ITEM_ID }, { item: { id: 5, title: 9, revision: 'x', disposition: 3, resumption: 'bad' }, evidence: [[1], null, 'x'] }).line).toBe('Read tracking item · item 3f9a1c2e');
    expect(call({ op: 'frobnicate' }, receipt()).line).toBe('Tracking call · frobnicate');
    expect(summarizeTrackingCall({ input: {}, resultText: '', isError: false, hasResult: true }).line).toBe('Tracking call');
    expect(summarizeTrackingCall({ input: { request: 'str' }, resultText: 'x', isError: true, hasResult: true }).tone).toBe('error');
    expect(call({ op: 'coverage' }, { summary: 'bad' }).line).toBe('Checked tracking coverage');
    // tolerates an unwrapped operation
    expect(summarizeTrackingCall({ input: { op: 'list' }, resultText: JSON.stringify(listPage()), isError: false, hasResult: true }).line).toContain('5 active');
  });

  it('keeps hostile stored text as plain strings and bounds long titles', () => {
    const hostile = '<img src=x onerror=alert(1)> ' + 'A'.repeat(300);
    const s = call({ op: 'read', id: ITEM_ID }, readDetail({ title: hostile }));
    expect(s.line).toContain('<img src=x onerror=alert(1)>');
    expect(s.line.length).toBeLessThan(200);
    expect(s.title!.length).toBeLessThanOrEqual(160);
  });
});

describe('collectTrackingTitleHints', () => {
  it('collects titles from read/list results and successful record/update', () => {
    const hints = collectTrackingTitleHints([
      { input: trackingInput({ op: 'read', id: ITEM_ID }), resultText: JSON.stringify(readDetail()), isError: false, hasResult: true },
      { input: trackingInput({ op: 'list' }), resultText: JSON.stringify(listPage()), isError: false, hasResult: true },
      { input: trackingInput({ op: 'record', record: { title: 'Fresh item' } }), resultText: JSON.stringify(receipt('applied', 'new-id')), isError: false, hasResult: true },
      { input: trackingInput({ op: 'update', id: 'upd-id', title: 'Updated title' }), resultText: JSON.stringify(receipt('applied', 'upd-id')), isError: false, hasResult: true },
      { input: trackingInput({ op: 'update', id: 'failed-id', title: 'Never applied' }), resultText: REVISION_CONFLICT, isError: true, hasResult: true },
      { input: trackingInput({ op: 'update', id: 'pending-id', title: 'Not yet' }), resultText: '', isError: false, hasResult: false },
    ]);
    expect(hints.get(ITEM_ID)).toBe('Ship the tracking card');
    expect(hints.get(OTHER_ID)).toBe('Ask about retention');
    expect(hints.get('new-id')).toBe('Fresh item');
    expect(hints.get('upd-id')).toBe('Updated title');
    expect(hints.has('failed-id')).toBe(false);
    expect(hints.has('pending-id')).toBe(false);
  });
});

describe('groupTrackingLookups', () => {
  type Item = { toolId: string; tracking?: TrackingStripInfo | undefined };
  const item = (toolId: string, request: Record<string, unknown> | null, result?: unknown, isError = false): Item => {
    if (!request) return { toolId };
    const summary = call(request, result, { isError });
    return { toolId, tracking: trackingStripInfo(summary) };
  };
  const read = (id: string) => item(id, { op: 'read', id: ITEM_ID }, readDetail());
  const group = (items: Item[]) => groupTrackingLookups(items, (i) => i.toolId);

  it('collapses runs of successful reads and keeps singletons as items', () => {
    const entries = group([read('a'), read('b'), read('c')]);
    expect(entries).toHaveLength(1);
    expect(entries[0]).toMatchObject({ kind: 'group', label: '3 tracking reads', key: 'tracking-group-a' });
    expect(group([read('a')])).toEqual([{ kind: 'item', item: expect.anything(), index: 0 }]);
  });

  it('a conflict or pending call splits the run and stays its own entry', () => {
    const conflict = item('x', { op: 'read', id: ITEM_ID }, REVISION_CONFLICT, true);
    const pending = item('p', { op: 'read', id: ITEM_ID }, undefined);
    const entries = group([read('a'), read('b'), conflict, read('c'), read('d'), pending, read('e')]);
    expect(entries.map((e) => e.kind)).toEqual(['group', 'item', 'group', 'item', 'item']);
    expect(entries[1]).toMatchObject({ kind: 'item', item: { toolId: 'x' } });
    expect(entries[3]).toMatchObject({ kind: 'item', item: { toolId: 'p' } });
  });

  it('does not merge reads separated by other tools or mutations', () => {
    const update = item('u', { op: 'update', id: ITEM_ID, expected_revision: 1, kind: 'bookmark', title: 'T', note: '', resumption: '', reviewed_evidence_ordinal: 0, references: [] }, receipt());
    const entries = group([read('a'), item('bash', null), read('b'), update, read('c')]);
    expect(entries.every((e) => e.kind === 'item')).toBe(true);
  });

  it('labels mixed lookups and counts reads needing review', () => {
    const list = item('l', { op: 'list' }, listPage());
    const review = item('r', { op: 'read', id: ITEM_ID }, readDetail({ reviewRequired: true }));
    const [entry] = group([list, review]);
    expect(entry).toMatchObject({ kind: 'group', label: '2 tracking lookups', reviewCount: 2 });
  });
});
