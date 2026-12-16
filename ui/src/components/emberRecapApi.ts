import * as v from 'valibot';

const mode = v.picklist(['off', 'paused', 'on']);
const count = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const card = v.object({
  id: count,
  revision: count,
  title: v.string(),
  where_left: v.string(),
  why_now: v.string(),
  posture: v.picklist(['active', 'waiting', 'revisit', 'dormant', 'settled']),
  claims: v.array(v.object({
    kind: v.string(),
    text: v.string(),
    corrected: v.boolean(),
    source: v.object({
      transcript_id: v.string(),
      message_id: v.string(),
      part: count,
      start: count,
      end: count,
      digest: v.string(),
    }),
  })),
  corrected: v.boolean(),
});
const recap = v.object({
  mode,
  provider: v.nullable(v.picklist(['Codex', 'OpenAI Responses'])),
  coverage: v.picklist(['off', 'paused', 'catching_up', 'caught_up', 'budget_limited', 'source_unavailable', 'route_unavailable', 'retrying']),
  attempts_today: count,
  input_bytes_today: count,
  input_tokens_today: v.nullable(count),
  output_tokens_today: v.nullable(count),
  unmatched_feedback: count,
  unavailable_rows: count,
  topics: v.array(card),
  next_cursor: v.nullable(count),
  omitted_topics: count,
});

export type RecapMode = v.InferOutput<typeof mode>;
export type RecapCard = v.InferOutput<typeof card>;
export type Recap = v.InferOutput<typeof recap>;
export type RecapFeedback = { kind: 'correct'; text: string } | { kind: 'dismiss' };

type RecapChange =
  | { kind: 'mode'; mode: RecapMode }
  | { kind: 'rebuild' }
  | { kind: 'feedback'; topic: Pick<RecapCard, 'id' | 'revision'>; feedback: RecapFeedback };

const ROOT = '/api/global/coordinator/recap';

export async function readEmberRecap(signal: AbortSignal, cursor?: number): Promise<Recap> {
  const query = cursor === undefined ? '' : `?cursor=${cursor}`;
  const response = await fetch(`${ROOT}${query}`, { signal, cache: 'no-store' });
  if (!response.ok) throw new Error('Could not load Ember recap');
  return v.parse(recap, await response.json());
}

export async function changeEmberRecap(change: RecapChange): Promise<'saved' | 'stale'> {
  const json = (body: unknown) => ({ headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  let response: Response;
  switch (change.kind) {
    case 'mode':
      response = await fetch(ROOT, { method: 'PUT', ...json({ mode: change.mode }) });
      break;
    case 'rebuild':
      response = await fetch(`${ROOT}/rebuild`, { method: 'POST' });
      break;
    case 'feedback':
      response = await fetch(`${ROOT}/feedback`, { method: 'POST', ...json({
        topic_id: change.topic.id,
        revision: change.topic.revision,
        feedback: change.feedback,
      }) });
      if (response.status === 409) return 'stale';
      break;
  }
  if (response.status !== 204) throw new Error('Could not save Ember recap change');
  return 'saved';
}
