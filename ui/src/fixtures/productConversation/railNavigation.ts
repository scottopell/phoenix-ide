import type { EnrichedMessage } from '../../generated/EnrichedMessage';
import { getProductConversationScenario } from './scenarios';
import type { OrdinaryProductConversationScenario } from './types';

const PROMPTS = [
  'The deploy on the staging host hung after the migration step. Find out why before changing anything.',
  'Ok, propose a fix that does not add another retry loop.',
  'Also check whether the launchd helper still captures the interpreter path when uv upgrades CPython underneath it.',
  'Go ahead',
  'CI is red on the devpy lane, is that ours?',
  'Write the regression test first, then show me the failure.',
];

const FINDING = 'The migration holds the writer lock while it rebuilds the covering index, and the health probe opens a second connection that waits on the same lock. '
  + 'The probe times out after thirty seconds, so the supervisor restarts the candidate and the rebuild starts over. Nothing is corrupted, but each restart repeats the whole rebuild from the beginning.';

const PAIRS_PER_SEGMENT = 24;
const GROUPED_TURNS = 8;
const GROUPED_REPLIES = 9;

/** A two-segment conversation with more than 64 chapters: prompts, significant
 *  prose and one context boundary. */
export function makeRailNavigationScenario(id: 'rail-navigation' | 'rail-navigation-narrow-pane' | 'rail-grouping' = 'rail-navigation'): OrdinaryProductConversationScenario {
  const base = { ...getProductConversationScenario('source-call-ordinary') };
  delete base.sourceSnapshot;
  const template = base.snapshot!.segments[0]!;
  const row = (segment: number) => `rail-row-${segment}`;
  const message = (segment: number, id: string, sequence: number, type: EnrichedMessage['message_type'], content: EnrichedMessage['content']): EnrichedMessage => ({
    message_id: id, conversation_id: row(segment), sequence_id: sequence, message_type: type,
    origin: type === 'user' ? { kind: 'user_api' } : { kind: 'unknown_historical' },
    event_presentation: null, question_resolution: null, content, display_data: null, usage_data: null, created_at: '2026-11-29T08:53:20.123Z',
  });
  const segments = [0, 1].map((segment) => {
    const messages = id === 'rail-grouping' ? Array.from({ length: GROUPED_TURNS * (GROUPED_REPLIES + 1) }, (_, position) => {
      const ordinal = segment * GROUPED_TURNS + Math.floor(position / (GROUPED_REPLIES + 1));
      const reply = position % (GROUPED_REPLIES + 1);
      return reply === 0
        ? message(segment, `rail-prompt-${ordinal}`, position + 1, 'user', { text: `${ordinal + 1}. ${PROMPTS[ordinal % PROMPTS.length]}` })
        : message(segment, `rail-reply-${ordinal}-${reply}`, position + 1, 'agent', [{ type: 'text', text: `### Step ${ordinal + 1}.${reply}\n\n${FINDING}` }]);
    }) : Array.from({ length: PAIRS_PER_SEGMENT }, (_, pair) => {
      const ordinal = segment * PAIRS_PER_SEGMENT + pair;
      return [
        message(segment, `rail-prompt-${ordinal}`, pair * 2 + 1, 'user', { text: `${ordinal + 1}. ${PROMPTS[ordinal % PROMPTS.length]}` }),
        message(segment, `rail-reply-${ordinal}`, pair * 2 + 2, 'agent', [{ type: 'text', text: ordinal % 4 === 3 ? 'Done.' : `Finding ${ordinal + 1}. ${FINDING}` }]),
      ];
    }).flat();
    if (segment === 0) messages.push(message(0, 'rail-boundary', messages.length + 1, 'continuation', { summary: 'Deploy hang diagnosed; fix pending.' }));
    return { ...template, segment_ordinal: segment, transcript_row_id: row(segment), slug: row(segment), title: 'Deploy hang', messages };
  });
  const rootRow = { transcript_row_id: row(0), slug: row(0), title: 'Deploy hang' };
  return {
    ...base, id, title: 'Desktop rail / prompts, replies and a boundary over 64 chapters',
    sourceIsGlobal: false,
    snapshot: {
      ...base.snapshot!, product_conversation_id: 'rail-product', canonical_route: '/product-conversations/rail-product',
      canonical_root: rootRow, requested_transcript_row_id: row(0), latest_transcript_row_id: row(1), writable_transcript_row_id: row(1),
      work_identity: null, source: null, chain_qa_compatibility: null,
      boundaries: [{ message_id: 'rail-boundary', predecessor_transcript_row_id: row(0), successor_transcript_row_id: row(1), represented_successor_opening_message_id: null, segment_ordinal: 0 }],
      presentation: { kind: 'state', display_name: 'Investigate staging deploy hang', presentation_mode: 'idle' },
      segments,
    },
  };
}
