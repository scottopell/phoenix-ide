import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ConversationReturnBreadcrumb } from './ConversationReturnBreadcrumb';
import { EmberRecapPanel } from './EmberRecapPanel';
import type { Recap, RecapCard } from './emberRecapApi';

const ROOT = '/api/global/coordinator/recap';
const HOME = '/global/ember?keep=1#message-origin';
const fetchRecap = vi.fn<typeof fetch>();

const topic = (id: number, overrides: Partial<RecapCard> = {}): RecapCard => ({
  id, revision: 1, title: `Topic ${id}`, where_left: 'We chose Tuesday.', why_now: 'Mina said she’d confirm.',
  posture: 'waiting', corrected: false, claims: [], ...overrides,
});

function reply(overrides: Partial<Recap> = {}) {
  const data: Recap = {
    mode: 'on', provider: 'Codex', coverage: 'caught_up', attempts_today: 2, input_bytes_today: 612,
    input_tokens_today: null, output_tokens_today: 0, unmatched_feedback: 0, unavailable_rows: 0,
    topics: [], next_cursor: null, omitted_topics: 0, ...overrides,
  };
  return Response.json(data);
}

function TranscriptDestination() {
  const location = useLocation();
  return <>
    <output>{location.pathname}{location.search}{location.hash}</output>
    <ConversationReturnBreadcrumb />
  </>;
}

function mount() {
  render(<MemoryRouter initialEntries={[HOME]}>
    <Routes>
      <Route path="/global/:slug" element={<EmberRecapPanel />} />
      <Route path="/transcript" element={<TranscriptDestination />} />
    </Routes>
  </MemoryRouter>);
}

function toggle() {
  const button = screen.getByRole('button', { name: 'What did we leave open?' });
  fireEvent.click(button);
  return button;
}

const noContent = () => new Response(null, { status: 204 });

function requests() {
  return fetchRecap.mock.calls.map(([url, init]) => [init?.method ?? 'GET', url, init?.body ? JSON.parse(String(init.body)) : null]);
}

beforeEach(() => {
  fetchRecap.mockReset();
  vi.stubGlobal('fetch', fetchRecap);
});
afterEach(() => vi.unstubAllGlobals());

describe('Ember recap', () => {
  it('makes no request while closed, reads saved coverage when opened, and reads afresh on reopen', async () => {
    fetchRecap
      .mockResolvedValueOnce(reply({ mode: 'off', coverage: 'off', topics: [topic(1)] }))
      .mockResolvedValueOnce(reply({ coverage: 'budget_limited', unmatched_feedback: 2 }));
    mount();
    expect(fetchRecap).not.toHaveBeenCalled();
    expect(toggle()).toHaveAttribute('aria-expanded', 'true');
    await screen.findByText('No scanning or recap output.', { exact: false });
    expect(screen.getByText(/2,048 recent transcript rows across at most four transcripts/)).toBeVisible();
    expect(screen.getByText('gpt-6-luna')).toBeVisible();
    expect(screen.getByText(/Only a configured OpenAI or Codex route/)).toHaveTextContent('Low reasoning');
    expect(screen.queryByRole('article')).not.toBeInTheDocument();
    expect(toggle()).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText(/2,048 recent transcript rows/)).not.toBeInTheDocument();
    expect(requests()).toEqual([['GET', ROOT, null]]);

    toggle();
    expect(await screen.findByText(/Budget limit reached/)).toBeVisible();
    expect(screen.getByText(/Usage today \(UTC\)/)).toHaveTextContent('2 attempts · 612 input bytes · observed tokens: unknown input / 0 output.');
    expect(screen.getByText('Feedback entries not matched to the current index: 2.')).toBeVisible();
    expect(screen.queryByRole('button', { name: /refresh/i })).not.toBeInTheDocument();
    expect(requests()).toEqual([['GET', ROOT, null], ['GET', ROOT, null]]);
  });

  it('discards a read that finishes after closing and reopening', async () => {
    let finishFirst!: (response: Response) => void;
    fetchRecap.mockReturnValueOnce(new Promise(resolve => { finishFirst = resolve; }))
      .mockResolvedValueOnce(reply({ coverage: 'source_unavailable' }));
    mount();
    toggle();
    toggle();
    expect(fetchRecap.mock.calls[0]?.[1]?.signal?.aborted).toBe(true);
    toggle();
    expect(await screen.findByText(/Source unavailable/)).toBeVisible();
    await act(async () => finishFirst(reply({ topics: [topic(88)] })));
    expect(screen.queryByRole('article')).not.toBeInTheDocument();
    expect(screen.getByText(/Source unavailable/)).toBeVisible();
  });

  it('shows the first five and only reads dormant and settled topics via the server cursor', async () => {
    fetchRecap.mockResolvedValueOnce(reply({
      topics: [topic(1), topic(2, { posture: 'revisit' }), topic(3), topic(4), topic(5)],
      next_cursor: 99, omitted_topics: 2,
    })).mockResolvedValueOnce(reply({ topics: [topic(6, { posture: 'dormant' }), topic(7, { posture: 'settled' })] }));
    mount();
    toggle();
    const more = await screen.findByRole('button', { name: 'More topics (2)' });
    expect(screen.getAllByRole('article')).toHaveLength(5);
    expect(within(screen.getByRole('article', { name: 'Topic 1' })).getByText('Waiting')).toBeVisible();
    expect(within(screen.getByRole('article', { name: 'Topic 2' })).getByText('Worth revisiting')).toBeVisible();
    expect(screen.getByText(/Caught up to the last observed Ember message/)).toBeVisible();
    expect(requests()).toEqual([['GET', ROOT, null]]);
    fireEvent.click(more);
    expect(await screen.findByText('Dormant')).toBeVisible();
    expect(screen.getByText('Settled')).toBeVisible();
    expect(screen.getAllByRole('article')).toHaveLength(7);
    expect(screen.queryByRole('button', { name: /more topics/i })).not.toBeInTheDocument();
    expect(requests()).toEqual([['GET', ROOT, null], ['GET', `${ROOT}?cursor=99`, null]]);
  });

  it('routes claims to an exact transcript and message and keeps the existing Ember return link', async () => {
    const source = { transcript_id: 'old%2Fember/雪', message_id: 'message:reply/5', part: 0, start: 17, end: 53, digest: 'sha256' };
    fetchRecap.mockResolvedValueOnce(reply({ topics: [topic(1, { claims: [
      { kind: 'attributed_fact', corrected: false, text: 'Mina said she’d confirm the room.', source },
      { kind: 'request', corrected: false, text: 'Invalid source ID', source: { ...source, transcript_id: '' } },
    ] })] }));
    mount();
    toggle();
    const citation = await screen.findByRole('link', { name: 'Open source 1: attributed fact' });
    const destination = '/transcript?source_transcript=old%252Fember%2F%E9%9B%AA#message-message%3Areply%2F5';
    expect(citation).toHaveAttribute('href', destination);
    expect(screen.getAllByRole('link')).toEqual([citation]);
    expect(screen.getByText('Source unavailable')).toBeVisible();
    fireEvent.click(citation);
    expect(screen.getByText(destination)).toBeVisible();
    const back = screen.getByRole('link', { name: '← from: Ember' });
    expect(back).toHaveAttribute('href', HOME);
    fireEvent.click(back);
    expect(screen.getByRole('button', { name: 'What did we leave open?' })).toHaveAttribute('aria-expanded', 'false');
    expect(requests()).toEqual([['GET', ROOT, null]]);
  });

  it('saves a selected correction verbatim, shows its attribution, and dismisses only on confirmation', async () => {
    const original = topic(4, { title: 'Mentoring', revision: 17 });
    const text = 'I spoke to them; I promised a harder assignment, not completion.';
    const corrected = { ...original, revision: 18, corrected: true, where_left: text };
    fetchRecap.mockResolvedValueOnce(reply({ topics: [original] }))
      .mockResolvedValueOnce(noContent()).mockResolvedValueOnce(reply({ topics: [corrected] }))
      .mockResolvedValueOnce(noContent()).mockResolvedValueOnce(reply());
    mount();
    toggle();
    fireEvent.click(await screen.findByRole('button', { name: 'Correct' }));
    const save = screen.getByRole('button', { name: 'Save correction' });
    expect(save).toBeDisabled();
    fireEvent.change(screen.getByRole('textbox', { name: 'Correction for Mentoring' }), { target: { value: text } });
    expect(requests()).toEqual([['GET', ROOT, null]]);
    fireEvent.click(save);
    expect(await screen.findByText('Your correction:')).toBeVisible();
    expect(screen.getByRole('article', { name: 'Mentoring' })).toHaveTextContent(text);
    expect(screen.queryByText('We chose Tuesday.')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(fetchRecap).toHaveBeenCalledTimes(3);
    fireEvent.click(screen.getByRole('button', { name: 'Confirm dismiss' }));
    expect(await screen.findByText('No saved topics in the scan window.')).toBeVisible();
    expect(requests()).toEqual([
      ['GET', ROOT, null], ['POST', `${ROOT}/feedback`, { topic_id: 4, revision: 17, feedback: { kind: 'correct', text } }],
      ['GET', ROOT, null], ['POST', `${ROOT}/feedback`, { topic_id: 4, revision: 18, feedback: { kind: 'dismiss' } }],
      ['GET', ROOT, null],
    ]);
  });

  it('does not retry stale feedback against a new revision without another user action', async () => {
    fetchRecap.mockResolvedValueOnce(reply({ topics: [topic(1)] }))
      .mockResolvedValueOnce(new Response(null, { status: 409 }))
      .mockResolvedValueOnce(reply({ topics: [topic(1, { revision: 2, title: 'Updated topic' })] }));
    mount();
    toggle();
    fireEvent.click(await screen.findByRole('button', { name: 'Dismiss' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm dismiss' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Your feedback was not applied');
    expect(screen.getByRole('article', { name: 'Updated topic' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Confirm dismiss' })).not.toBeInTheDocument();
    expect(requests()).toEqual([
      ['GET', ROOT, null], ['POST', `${ROOT}/feedback`, { topic_id: 1, revision: 1, feedback: { kind: 'dismiss' } }], ['GET', ROOT, null],
    ]);
  });

  it('rereads authoritative mode after an unconfirmed change without repeating the write', async () => {
    fetchRecap.mockResolvedValueOnce(reply({ topics: [topic(1)] }))
      .mockRejectedValueOnce(new Error('connection lost'))
      .mockResolvedValueOnce(reply({ mode: 'off', coverage: 'off' }));
    mount();
    toggle();
    fireEvent.click(await screen.findByRole('button', { name: 'Turn off' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not confirm the change');
    expect(screen.getByRole('button', { name: 'Enable recap' })).toBeVisible();
    expect(screen.queryByRole('article')).not.toBeInTheDocument();
    expect(requests()).toEqual([['GET', ROOT, null], ['PUT', ROOT, { mode: 'off' }], ['GET', ROOT, null]]);
  });

  it('requires explicit enable, pause, resume, rebuild, and off controls; paused cards remain readable', async () => {
    fetchRecap.mockResolvedValueOnce(reply({ mode: 'off', coverage: 'off' }))
      .mockResolvedValueOnce(noContent()).mockResolvedValueOnce(reply({ coverage: 'catching_up', topics: [topic(1)] }))
      .mockResolvedValueOnce(noContent()).mockResolvedValueOnce(reply({ mode: 'paused', coverage: 'paused', topics: [topic(1)] }))
      .mockResolvedValueOnce(noContent()).mockResolvedValueOnce(reply({ coverage: 'route_unavailable', topics: [topic(1)] }))
      .mockResolvedValueOnce(noContent()).mockResolvedValueOnce(reply({ coverage: 'catching_up' }))
      .mockResolvedValueOnce(noContent()).mockResolvedValueOnce(reply({ mode: 'off', coverage: 'off', topics: [topic(1)] }));
    mount();
    toggle();
    fireEvent.click(await screen.findByRole('button', { name: 'Enable recap' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Pause' }));
    expect(await screen.findByText(/Showing the last saved recap/)).toBeVisible();
    expect(screen.getByRole('article', { name: 'Topic 1' })).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Resume' }));
    expect(await screen.findByText(/No eligible OpenAI or Codex route/)).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Rebuild index' }));
    expect(screen.getByText(/history, saved feedback, and today’s usage stay intact/)).toBeVisible();
    expect(fetchRecap).toHaveBeenCalledTimes(7);
    fireEvent.click(screen.getByRole('button', { name: 'Confirm rebuild' }));
    expect(await screen.findByText(/Catching up/)).toBeVisible();
    expect(screen.getByText(/Usage today/)).toHaveTextContent('2 attempts');
    fireEvent.click(screen.getByRole('button', { name: 'Turn off' }));
    expect(await screen.findByRole('button', { name: 'Enable recap' })).toBeVisible();
    expect(screen.queryByRole('article')).not.toBeInTheDocument();
    expect(requests().filter(([method]) => method !== 'GET')).toEqual([
      ['PUT', ROOT, { mode: 'on' }], ['PUT', ROOT, { mode: 'paused' }], ['PUT', ROOT, { mode: 'on' }],
      ['POST', `${ROOT}/rebuild`, null], ['PUT', ROOT, { mode: 'off' }],
    ]);
  });
});
