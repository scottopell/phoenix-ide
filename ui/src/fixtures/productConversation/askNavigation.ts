import type { EnrichedMessage } from '../../generated/EnrichedMessage';
import type { QuestionResolution } from '../../generated/QuestionResolution';
import type { QueuedSteeringMessage } from '../../api';
import { getProductConversationScenario } from './scenarios';
import type { OrdinaryProductConversationScenario } from './types';

const ROW = 'ask-row';
const TOOL_USE_ID = 'reused-provider-call';

const ANALYSIS = 'The covering index can be rebuilt online or offline. Rebuilding online keeps the writer lock short but doubles the disk used while it runs, and the staging host has little room. '
  + 'Rebuilding offline is simpler and needs no extra space, but every client waits until it finishes, which took about four minutes on the copy I measured.';

const options = [{ label: 'Online', description: 'Short lock, double disk' }, { label: 'Offline', description: 'Simple, four minute outage' }];

/** Dismissed, historical-unresolved, rejected, answered and pending asks, all
 *  sharing one provider tool-use id. The pending ask shares its message with
 *  significant prose, or with `-queued` stands alone before queued prompts. */
export function makeAskNavigationScenario(id: 'ask-navigation' | 'ask-navigation-queued' = 'ask-navigation'): OrdinaryProductConversationScenario {
  const base = { ...getProductConversationScenario('source-call-ordinary') };
  delete base.sourceSnapshot;
  const template = base.snapshot!.segments[0]!;
  const messages: EnrichedMessage[] = [];
  const push = (id: string, type: EnrichedMessage['message_type'], content: unknown, extra: Partial<EnrichedMessage> = {}) => {
    messages.push({
      message_id: id, conversation_id: ROW, sequence_id: messages.length + 1, message_type: type,
      origin: type === 'user' ? { kind: 'user_api' } : { kind: 'unknown_historical' }, event_presentation: null, question_resolution: null,
      content, display_data: null, usage_data: null, created_at: '2026-11-29T08:53:20.123Z', ...extra,
    });
  };
  const ask = (id: string, question: string, { prose, rejected = false }: { prose?: string; rejected?: boolean } = {}) => {
    push(id, 'agent', [
      ...(prose ? [{ type: 'text', text: prose }] : []),
      { type: 'tool_use', id: TOOL_USE_ID, name: 'ask_user_question', input: { questions: [{ header: 'Choice', question, options, multiSelect: false }] } },
    ]);
    push(`${id}-result`, 'tool', { tool_use_id: TOOL_USE_ID, content: rejected ? 'Duplicate question text' : 'Awaiting user response. See following message for answers.', is_error: rejected });
  };
  const resolution = (ask_message_id: string, outcome: QuestionResolution['outcome']): QuestionResolution => ({ ask_message_id, outcome });

  push('ask-prompt', 'user', { text: 'The deploy on the staging host hung after the migration step. Find out why.' });
  push('ask-finding', 'agent', [{ type: 'text', text: `The migration holds the writer lock while it rebuilds the covering index. ${ANALYSIS}` }]);
  ask('ask-closed', 'Which staging host should I inspect?');
  push('ask-closed-next', 'user', { text: 'Continue from the restart.' });
  ask('ask-dismissed', 'May I restart the supervisor now?');
  push('ask-dismissed-marker', 'system', { text: '[ask-user-question-dismissed]' }, {
    display_data: { hidden: true }, question_resolution: resolution('ask-dismissed', 'dismissed'),
  });
  push('ask-dismissed-next', 'user', { text: 'Leave it running, look at the logs instead.' });
  ask('ask-rejected', 'Rejected question must not be a stop', { rejected: true });
  ask('ask-answered', 'Should the probe share the writer connection?');
  push('ask-answer', 'user', { text: 'Here are my answers:\n\nShould the probe share the writer connection?\nNo' }, {
    question_resolution: resolution('ask-answered', 'answered'),
  });
  push('ask-fix', 'agent', [{ type: 'text', text: `The probe now opens a read-only connection that never waits on the writer. ${ANALYSIS}` }]);
  push('ask-index', 'user', { text: 'Good. Now fix the index rebuild itself.' });
  ask('ask-pending', 'Rebuild the covering index online or offline?', id === 'ask-navigation' ? { prose: ANALYSIS } : {});

  const row = { transcript_row_id: ROW, slug: ROW, title: 'Deploy hang' };
  return {
    ...base, id, title: 'Agent questions as navigation stops',
    sourceIsGlobal: false,
    // Steering accepted while the question waits: prompt chapters after the ask.
    ...(id === 'ask-navigation-queued' ? {
      steeringMessages: Array.from({ length: 8 }, (_, index): QueuedSteeringMessage => ({
        message_id: `ask-queued-${index}`, origin: { kind: 'user_api' }, images: [], files: [],
        text: `Queued prompt ${index + 1}: after the index is rebuilt, rerun the restart drill on staging.\n\n${ANALYSIS}`,
      })),
    } : {}),
    latestConversationState: {
      type: 'awaiting_user_response', request_id: 'ask-request', ask_message_id: 'ask-pending',
      questions: [{ header: 'Rebuild', question: 'Rebuild the covering index online or offline?', options, multiSelect: false }],
    },
    snapshot: {
      ...base.snapshot!, product_conversation_id: 'ask-product', canonical_route: '/product-conversations/ask-product',
      canonical_root: row, requested_transcript_row_id: ROW, latest_transcript_row_id: ROW, writable_transcript_row_id: ROW,
      work_identity: null, source: null, chain_qa_compatibility: null, boundaries: [],
      presentation: { kind: 'state', display_name: 'Investigate staging deploy hang', presentation_mode: 'needs_action' },
      segments: [{ ...template, segment_ordinal: 0, ...row, messages }],
    },
  };
}
