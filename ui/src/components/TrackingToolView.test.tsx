import { describe, expect, it, vi, beforeEach } from 'vitest';
import { fireEvent, render, screen, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import type { Message } from '../api';
import { ToolOnlyAgentTurnGroup, ToolUseBlock } from './MessageComponents';
import {
  agentWith, coverage, ITEM_ID, listPage, readDetail, receipt, resultMessage, REVISION_CONFLICT, trackingInput,
} from '../testFixtures/trackingTool';

let mockDensity: 'full' | 'compact' = 'full';

vi.mock('../hooks/useDensity', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../hooks/useDensity')>();
  return { ...actual, useDensity: () => ({ density: mockDensity, setDensity: vi.fn() }) };
});

vi.mock('../utils/clipboard', () => ({ copyToClipboard: vi.fn().mockResolvedValue(true) }));

beforeEach(() => {
  mockDensity = 'full';
  Element.prototype.scrollIntoView = vi.fn();
});

const block = (id: string, request: Record<string, unknown>) => ({ type: 'tool_use' as const, id, name: 'tracking', input: trackingInput(request) });

function renderBlock(b: ReturnType<typeof block>, result: Message | undefined, hints?: ReadonlyMap<string, string>) {
  return render(
    <MemoryRouter>
      <ToolUseBlock block={b} result={result} onOpenFile={undefined} showMissingResult={false} {...(hints ? { trackingTitleHints: hints } : {})} />
    </MemoryRouter>,
  );
}

describe('expanded tracking card', () => {
  it('answers what/to-what/did-it-work at the top and tucks detail behind collapsed disclosures', () => {
    const { container } = renderBlock(block('t1', { op: 'read', id: ITEM_ID, after_evidence_ordinal: 0 }), resultMessage('t1', readDetail({ reviewRequired: true })));
    expect(container.querySelector('.tracking-tool-line')).toHaveTextContent('Read tracking item · Ship the tracking card · rev 4 · new evidence to review');
    expect(screen.getByText('Requested work')).toBeVisible();
    expect(screen.getByText('New evidence to review')).toBeVisible();
    expect(screen.getByText('Resume with the old plan')).toBeVisible();
    const details = Array.from(container.querySelectorAll('details'));
    expect(details.map((d) => d.querySelector('summary')!.textContent)).toEqual([
      'Evidence (1)', 'References (2)', 'Revisions', 'Provenance (3)', 'Raw input', 'Raw output',
    ]);
    expect(details.every((d) => !d.open)).toBe(true);
    expect(within(details[0]!).getByText('please make tracking readable')).toBeInTheDocument();
    expect(details[1]).toHaveTextContent('PR scottopell/phoenix-ide#1550');
    expect(details[2]).toHaveTextContent('Item revision');
    expect(details[5]!.querySelector('pre')!.textContent).toContain('"registry_revision": 12');
    const visibleOutsideDetails = Array.from(container.querySelectorAll('.tool-block > :not(details)')).map((el) => el.textContent).join(' ');
    expect(visibleOutsideDetails).not.toMatch(/[{}]|registry_revision/);
    expect(visibleOutsideDetails).not.toContain(ITEM_ID);
  });

  it('shows a bookmark badge and the retirement reason for retire', () => {
    const { container } = renderBlock(
      block('t1', { op: 'retire', id: ITEM_ID, expected_revision: 4, disposition: 'dismissed', reason: 'superseded by the new plan' }),
      resultMessage('t1', receipt()),
      new Map([[ITEM_ID, 'Ask about retention']]),
    );
    expect(container.querySelector('.tracking-tool-line')).toHaveTextContent('Retired tracking item · Ask about retention · dismissed · applied');
    expect(screen.getByText('Retirement reason')).toBeVisible();
    expect(screen.getByText('superseded by the new plan')).toBeVisible();
  });

  it('labels bookmarks distinctly from requested work on record', () => {
    renderBlock(block('t1', { op: 'record', record: { kind: 'bookmark', title: 'Ask about retention', note: 'n', resumption: '', references: [], evidence: [] } }), resultMessage('t1', receipt()));
    expect(screen.getAllByText('Bookmark').length).toBeGreaterThan(0);
    expect(screen.queryByText('Requested work')).not.toBeInTheDocument();
  });

  it('renders list rows and coverage facts', () => {
    const list = renderBlock(block('t1', { op: 'list', include_retired: false }), resultMessage('t1', listPage(true)));
    expect(list.container.querySelector('.tracking-tool-line')).toHaveTextContent('Listed tracking items · 5 active · 2 need review · more');
    expect(screen.getByText('Ask about retention')).toBeVisible();
    list.unmount();
    renderBlock(block('t2', { op: 'coverage' }), resultMessage('t2', coverage('retry_backoff')));
    expect(screen.getByText('Blocker')).toBeVisible();
    expect(screen.getByText('retry backoff')).toBeVisible();
  });

  it('shows a plain-language error with the raw error behind a disclosure', () => {
    const { container } = renderBlock(
      block('t1', { op: 'update', id: ITEM_ID, expected_revision: 3, kind: 'bookmark', title: 'Title', note: '', resumption: '', reviewed_evidence_ordinal: 0, references: [] }),
      resultMessage('t1', REVISION_CONFLICT, { isError: true }),
    );
    expect(container.querySelector('.tracking-tool-line')).toHaveTextContent('Update failed · Title · Revision conflict — reread needed');
    const raw = within(container.querySelector('details:has(.tracking-tool-raw)') as HTMLElement);
    expect(raw.getByText(REVISION_CONFLICT)).toBeInTheDocument();
    expect((container.querySelector('details') as HTMLDetailsElement).open).toBe(false);
    expect(container.querySelector('.tool-block')).toHaveClass('error');
  });

  it('renders hostile stored text as inert text', () => {
    const hostile = '<img src=x onerror="window.__pwned=1"><script>window.__pwned=2</script>';
    const detail = readDetail({ title: hostile });
    (detail['item'] as Record<string, unknown>)['note'] = hostile;
    (detail['evidence'] as unknown[]) = [[1, { instance_id: 'i', transcript_id: 't', message_id: 'm', quotation: hostile }]];
    const { container } = renderBlock(block('t1', { op: 'read', id: ITEM_ID }), resultMessage('t1', detail));
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('.tracking-tool-line')!.textContent).toContain('<img src=x');
    expect((window as unknown as Record<string, unknown>)['__pwned']).toBeUndefined();
  });

  it('degrades safely for pending, cleared and malformed results', () => {
    const pending = renderBlock(block('t1', { op: 'read', id: ITEM_ID }), undefined);
    expect(pending.container.querySelector('.tracking-tool-line')).toHaveTextContent('Reading tracking item · item 3f9a1c2e');
    pending.unmount();
    const cleared = renderBlock(block('t2', { op: 'read', id: ITEM_ID }), resultMessage('t2', ''));
    expect(cleared.container.querySelector('.tracking-tool-line')).toHaveTextContent('result unavailable');
    cleared.unmount();
    const malformed = renderBlock(block('t3', { op: 'read', id: ITEM_ID }), resultMessage('t3', '{"item": '));
    expect(malformed.container.querySelector('.tracking-tool-line')).toHaveTextContent('result unavailable');
    expect(malformed.container.querySelector('details:last-of-type pre')!.textContent).toBe('{"item": ');
  });

  it('highlights a find match inside visible notes and list rows', () => {
    const note = render(
      <MemoryRouter>
        <ToolUseBlock
          block={block('t1', { op: 'read', id: ITEM_ID })}
          result={resultMessage('t1', readDetail())}
          onOpenFile={undefined}
          showMissingResult={false}
          activeHighlight={{ owner: 'tool-result', toolUseId: 't1', fragmentId: 'tracking-note-0', start: 0, end: 10 }}
        />
      </MemoryRouter>,
    );
    expect(note.container.querySelector('[data-fragment-id="tracking-note-0"] mark')).toHaveTextContent('Historical');
    note.unmount();
    const row = render(
      <MemoryRouter>
        <ToolUseBlock
          block={block('t2', { op: 'list' })}
          result={resultMessage('t2', listPage())}
          onOpenFile={undefined}
          showMissingResult={false}
          activeHighlight={{ owner: 'tool-result', toolUseId: 't2', fragmentId: 'tracking-row-1-title', start: 4, end: 9 }}
        />
      </MemoryRouter>,
    );
    expect(row.container.querySelector('[data-fragment-id="tracking-row-1-title"] mark')).toHaveTextContent('about');
  });

  it('highlights a find match inside the visible summary line', () => {
    const { container } = render(
      <MemoryRouter>
        <ToolUseBlock
          block={block('t1', { op: 'read', id: ITEM_ID })}
          result={resultMessage('t1', readDetail())}
          onOpenFile={undefined}
          showMissingResult={false}
          activeHighlight={{ owner: 'tool-input', toolUseId: 't1', fragmentId: 'tool-use-input', start: 21, end: 29 }}
        />
      </MemoryRouter>,
    );
    expect(container.querySelector('.tracking-tool-line mark')).toHaveTextContent('Ship the');
  });
});

describe('compact tracking strip', () => {
  const readUse = (id: string) => block(id, { op: 'read', id: ITEM_ID, after_evidence_ordinal: 0 });

  function renderGroup(members: Array<{ message: Message; results: Array<[string, Message]> }>) {
    return render(
      <MemoryRouter>
        <ToolOnlyAgentTurnGroup members={members.map((m, i) => ({
          kind: 'agent_turn' as const, key: m.message.message_id, agent: m.message, toolResultsByUseId: new Map(m.results), isFirstInTurn: i === 0,
        }))} />
      </MemoryRouter>,
    );
  }

  it('shows verb + title + outcome in the compact card instead of ids or JSON', () => {
    mockDensity = 'compact';
    renderGroup([{
      message: agentWith('m1', [block('u1', { op: 'update', id: ITEM_ID, expected_revision: 4, kind: 'bookmark', title: 'Ask about retention', note: '', resumption: '', reviewed_evidence_ordinal: 0, references: [] })]),
      results: [['u1', resultMessage('u1', receipt())]],
    }]);
    const card = document.querySelector('.compact-tool-card.tracking')!;
    expect(card).toHaveTextContent('Updated tracking item · Ask about retention · applied');
    expect(card.textContent).not.toContain(ITEM_ID);
    expect(card.textContent).not.toContain('request');
  });

  it('groups repeated reads, keeps each inspectable and never hides a conflict', () => {
    mockDensity = 'compact';
    const conflict = block('u-conflict', { op: 'update', id: ITEM_ID, expected_revision: 1, kind: 'bookmark', title: 'Title', note: '', resumption: '', reviewed_evidence_ordinal: 0, references: [] });
    const m1 = agentWith('m1', [readUse('r1'), readUse('r2')], 2);
    const m2 = agentWith('m2', [readUse('r3'), conflict], 3);
    renderGroup([
      { message: m1, results: [['r1', resultMessage('r1', readDetail())], ['r2', resultMessage('r2', readDetail({ id: 'second-id', title: 'Second item' }))]] },
      { message: m2, results: [['r3', resultMessage('r3', readDetail({ id: 'third-id', title: 'Third item' }))], ['u-conflict', resultMessage('u-conflict', REVISION_CONFLICT, { isError: true })]] },
    ]);

    const strip = screen.getByRole('list', { name: 'Tool calls' });
    const chip = within(strip).getByRole('button', { name: /3 tracking reads/ });
    expect(chip).toHaveAttribute('aria-expanded', 'false');
    expect(chip).toHaveAttribute('title', 'Ship the tracking card\nSecond item\nThird item');
    // the conflict is its own visible card outside the group chip
    const errorCard = strip.querySelector('.compact-tool-card.error')!;
    expect(errorCard).toHaveTextContent('Update failed · Title · Revision conflict — reread needed');
    expect(errorCard.closest('.tracking-read-group')).toBeNull();
    expect(strip.querySelectorAll('.compact-tool-card[data-tool-id]')).toHaveLength(1);
    // one copy button per owner message even while the group is collapsed
    expect(strip.querySelectorAll('.compact-tool-owner-copy')).toHaveLength(2);

    // collapsed members stay addressable for message jumps and deep links
    const anchors = Array.from(strip.querySelectorAll('.tracking-read-group-anchor'));
    expect(anchors.map((a) => [a.getAttribute('data-message-id'), a.getAttribute('data-tool-id')])).toEqual([['m1', 'r1'], ['m1', 'r2'], ['m2', 'r3']]);

    fireEvent.click(chip);
    expect(chip).toHaveAttribute('aria-expanded', 'true');
    expect(strip.querySelectorAll('.tracking-read-group-anchor')).toHaveLength(0);
    const cards = strip.querySelectorAll('.tracking-read-group .compact-tool-card[data-tool-id]');
    expect(Array.from(cards).map((c) => c.getAttribute('data-tool-id'))).toEqual(['r1', 'r2', 'r3']);
    expect(cards[1]).toHaveTextContent('Read tracking item · Second item · rev 4');
    expect(strip.querySelectorAll('.compact-tool-owner-copy')).toHaveLength(2);

    // each individual call is still inspectable
    fireEvent.click(within(cards[1] as HTMLElement).getByRole('button', { name: /tracking:.*Second item.*expand tool detail/ }));
    const detail = document.querySelector('.compact-tool-selected-detail [data-tool-id="r2"]');
    expect(detail).not.toBeNull();
    expect(detail!.querySelector('.tracking-tool-line')).toHaveTextContent('Read tracking item · Second item · rev 4');
  });

  it('resolves a retire title from a sibling read in the same group when expanded', () => {
    mockDensity = 'compact';
    const read = agentWith('m1', [readUse('r1')], 2);
    const retire = agentWith('m2', [block('u1', { op: 'retire', id: ITEM_ID, expected_revision: 4, disposition: 'resolved', reason: 'shipped' })], 3);
    renderGroup([
      { message: read, results: [['r1', resultMessage('r1', readDetail())]] },
      { message: retire, results: [['u1', resultMessage('u1', receipt())]] },
    ]);
    const retireCard = document.querySelector('.compact-tool-card[data-tool-id="u1"]')!;
    expect(retireCard).toHaveTextContent('Retired tracking item · Ship the tracking card · resolved · applied');
    fireEvent.click(within(retireCard as HTMLElement).getByRole('button', { name: /expand tool detail/ }));
    expect(document.querySelector('.compact-tool-selected-detail .tracking-tool-line')).toHaveTextContent('Retired tracking item · Ship the tracking card');
  });

  it('does not group a lone read', () => {
    mockDensity = 'compact';
    renderGroup([{ message: agentWith('m1', [readUse('r1')]), results: [['r1', resultMessage('r1', readDetail())]] }]);
    expect(document.querySelector('.tracking-read-group')).toBeNull();
    expect(document.querySelectorAll('.compact-tool-card')).toHaveLength(1);
  });
});
