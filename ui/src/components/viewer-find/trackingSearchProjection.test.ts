import { describe, expect, it } from 'vitest';
import type { RenderUnit } from '../../conversation/renderUnits';
import { buildConversationSearchProjection } from './searchProjections';
import {
  agentWith, ITEM_ID, listPage, readDetail, receipt, resultMessage, REVISION_CONFLICT, trackingInput,
} from '../../testFixtures/trackingTool';

const use = (id: string, request: Record<string, unknown>) => ({ type: 'tool_use', id, name: 'tracking', input: trackingInput(request) });

describe('tracking tool find-in-conversation projection', () => {
  it('indexes only the visible plain-language summary, not hidden raw JSON', () => {
    const agent = agentWith('a1', [use('t-read', { op: 'read', id: ITEM_ID })]);
    const units: RenderUnit[] = [{
      kind: 'agent_turn', key: 'a1', isFirstInTurn: true, agent,
      toolResultsByUseId: new Map([['t-read', resultMessage('t-read', readDetail())]]),
    }];
    const projection = buildConversationSearchProjection(units, 'Ship the tracking card', { density: 'full' });
    expect(projection.matches).toHaveLength(1);
    expect(projection.sources.find((s) => s.fragmentId === 'tool-use-input')?.text)
      .toBe('Read tracking item · Ship the tracking card · rev 4');
    // raw payload fields live behind collapsed <details>; they are not searchable
    expect(buildConversationSearchProjection(units, 'registry_revision', { density: 'full' }).matches).toHaveLength(0);
    expect(buildConversationSearchProjection(units, 'please make tracking readable', { density: 'full' }).matches).toHaveLength(0);
    expect(buildConversationSearchProjection(units, ITEM_ID, { density: 'full' }).matches).toHaveLength(0);
  });

  it('uses turn-group scope for titles of retire/reopen/append calls', () => {
    const read = agentWith('a-read', [use('t-read', { op: 'read', id: ITEM_ID })], 1);
    const retire = agentWith('a-retire', [use('t-retire', { op: 'retire', id: ITEM_ID, expected_revision: 4, disposition: 'resolved', reason: 'done' })], 3);
    const units: RenderUnit[] = [{
      kind: 'tool_only_agent_turn_group', key: 'g1',
      members: [
        { kind: 'agent_turn', key: 'a-read', isFirstInTurn: true, agent: read, toolResultsByUseId: new Map([['t-read', resultMessage('t-read', readDetail())]]) },
        { kind: 'agent_turn', key: 'a-retire', isFirstInTurn: false, agent: retire, toolResultsByUseId: new Map([['t-retire', resultMessage('t-retire', receipt())]]) },
      ],
    }];
    const projection = buildConversationSearchProjection(units, 'Retired tracking item · Ship the tracking card', { density: 'compact' });
    expect(projection.matches).toHaveLength(1);
  });

  it('indexes the plain error summary and not the raw error text', () => {
    const agent = agentWith('a1', [use('t1', { op: 'update', id: ITEM_ID, expected_revision: 3, kind: 'bookmark', title: 'Title', note: '', resumption: '', reviewed_evidence_ordinal: 0, references: [] })]);
    const units: RenderUnit[] = [{
      kind: 'agent_turn', key: 'a1', isFirstInTurn: true, agent,
      toolResultsByUseId: new Map([['t1', resultMessage('t1', REVISION_CONFLICT, { isError: true })]]),
    }];
    expect(buildConversationSearchProjection(units, 'Revision conflict — reread needed', { density: 'full' }).matches).toHaveLength(1);
    expect(buildConversationSearchProjection(units, 'Serialization error', { density: 'full' }).matches).toHaveLength(0);
  });

  it('indexes visible list rows and notes with fragment reveal targets, still excluding hidden JSON', () => {
    const agent = agentWith('a1', [use('t-list', { op: 'list' }), use('t-read', { op: 'read', id: ITEM_ID })]);
    const units: RenderUnit[] = [{
      kind: 'agent_turn', key: 'a1', isFirstInTurn: true, agent,
      toolResultsByUseId: new Map([
        ['t-list', resultMessage('t-list', listPage())],
        ['t-read', resultMessage('t-read', readDetail({ reviewRequired: true }))],
      ]),
    }];
    const list = buildConversationSearchProjection(units, 'Ask about retention', { density: 'full' });
    expect(list.matches).toHaveLength(1);
    const rowSource = list.sources.find((s) => s.fragmentId === 'tracking-row-1-title');
    expect(rowSource?.revealTarget).toEqual({ kind: 'tool-result-terminal', toolUseId: 't-list', fragmentId: 'tracking-row-1-title', family: 'opaque' });
    expect(buildConversationSearchProjection(units, 'Resume with the old plan', { density: 'full' }).matches).toHaveLength(1);
    expect(buildConversationSearchProjection(units, 'Historical note body', { density: 'full' }).sources.find((s) => s.fragmentId === 'tracking-note-0')).toBeDefined();
    // evidence quotations and revisions are inside collapsed disclosures
    expect(buildConversationSearchProjection(units, 'user_typed', { density: 'full' }).matches).toHaveLength(0);
  });
});
