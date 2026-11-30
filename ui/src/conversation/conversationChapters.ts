// Chapter derivation for the conversation navigation surface (strip or rail).
//
// Pure transform: HistoricalUnit[] -> Chapter[]. A sibling to
// `buildRenderUnits` (renderUnits.ts) — it does NOT change which messages
// render or how they group; it only classifies which already-built render
// units are skimmable "chapters" the navigation surface can jump to.
//
// Chapters are the conversation's signposts:
//   - every prompt (kind: 'prompt') except machine-generated inputs, decided
//     by typed provenance (`isNavigableInput`)
//   - every assistant text block at/over the significance threshold
//     (kind: 'prose'), reusing `isSignificantText` so the navigation surface and
//     the compact-density feature agree on what counts as "significant".
//   - every accepted blocking question (kind: 'ask')
//
// The emitted `unitIndex` is the position of the chapter's unit within the
// SAME `historicalUnits` array the caller passed in — which is the array
// MessageList feeds to VirtualTranscript (followed by tail units). The navigation surface
// uses it directly as the VirtualTranscript `scrollToIndex` target.

import type { InputOrigin, Message, ToolResultContent } from '../api';
import type { QuestionResolution } from '../generated/QuestionResolution';
import type { AgentTurnUnit, HistoricalUnit } from './renderUnits';
import { agentTurnsInHistoricalUnit } from './renderUnits';
import { isSignificantText } from '../hooks/useDensity';
import { safePrefix } from '../utils/textBounds';

export type ChapterKind = 'prompt' | 'prose' | 'ask' | 'boundary';

/** `closed` is an accepted question with no recorded resolution. */
export type AskState = 'pending' | 'answered' | 'dismissed' | 'closed';

export interface AskFacts {
  /** Recorded resolutions keyed by asking message. */
  resolutions: ReadonlyMap<string, QuestionResolution>;
  /** Asking message the newest member is waiting on. */
  pendingAskMessageId: string | null;
}

const NO_ASK_FACTS: AskFacts = { resolutions: new Map(), pendingAskMessageId: null };

export function collectQuestionResolutions(
  messages: readonly Message[],
): ReadonlyMap<string, QuestionResolution> {
  const resolutions = new Map<string, QuestionResolution>();
  for (const { question_resolution: resolution } of messages) {
    if (resolution) resolutions.set(resolution.ask_message_id, resolution);
  }
  return resolutions;
}

interface ChapterBase {
  /** Index of this chapter's unit within the `historicalUnits` array — i.e.
   *  its VirtualTranscript item index (tail units always follow historical units, so
   *  a historical unit's index is identical in both coordinate spaces). */
  unitIndex: number;
  /** Untruncated prompt / prose text. Each navigation surface truncates it
   *  when rendering. */
  label: string;
  /** Sequence id of the underlying message, when present — used for
   *  scroll-spy matching against rendered `data-sequence-id` nodes. Pending
   *  user messages and skill units have no sequence id yet. */
  sequenceId: number | undefined;
  /** Present only on input chapters; retained across render-unit rebuilding. */
  origin?: InputOrigin;
}

export interface PersistedChapterTarget {
  kind: 'persisted';
  messageId: string;
  transcriptId: string | undefined;
}

export type ChapterTarget = PersistedChapterTarget | { kind: 'pending' };

export type Chapter = ChapterBase & (
  | { kind: 'prompt'; target: ChapterTarget }
  | {
    kind: 'prose';
    target: PersistedChapterTarget;
    /** An operator input that yields no chapter (a skill invocation, an
     *  attachment-only message) came since the previous chapter or the start
     *  of loaded history. */
    followsUnlistedInput: boolean;
  }
  | { kind: 'ask'; target: PersistedChapterTarget; state: AskState }
  | { kind: 'boundary'; messageId: string; transcriptId: string }
);

/** Identity of a chapter. An ask and a prose chapter can share one message. */
export function chapterKey(chapter: Chapter): string {
  switch (chapter.kind) {
    case 'boundary':
      return chapter.messageId;
    case 'ask':
      return `ask:${chapter.target.messageId}`;
    case 'prose':
      return chapter.target.messageId;
    case 'prompt':
      return chapter.target.kind === 'persisted' ? chapter.target.messageId : `pending-${chapter.unitIndex}`;
  }
}

const LABEL_MAX_CHARS = 40;

/** Collapse whitespace and clip to a single readable line for a label. */
export function truncateLabel(text: string, max = LABEL_MAX_CHARS): string {
  const oneLine = text.replace(/\s+/g, ' ').trim();
  if (oneLine.length <= max) return oneLine;
  return `${safePrefix(oneLine, max - 1).trimEnd()}…`;
}

/** Whether an input's typed provenance makes it a navigation chapter
 *  rather than a machine-generated input. Decided only by
 *  `origin.kind`, never by message text. No default branch: a new origin kind
 *  fails to compile until it is classified here. */
export function isNavigableInput(origin: InputOrigin): boolean {
  switch (origin.kind) {
    case 'user_api':
    case 'coordinator_question_reply':
    case 'slack_gateway':
    case 'remote_api':
    case 'unknown_historical':
    case 'internal_conversation':
    case 'remote_conversation':
    case 'remote_coordinator':
    case 'sub_agent_task':
      return true;
    case 'system_generated':
    case 'scheduled_reminder':
    case 'subscription_event':
      return false;
  }
}

function userText(unit: Extract<HistoricalUnit, { kind: 'user' | 'pending_user' }>): string {
  // `pending_user` carries a PendingUserMessage (text on the object); `user`
  // carries a persisted Message (text under content). Both surface the same
  // prompt string.
  if (unit.kind === 'pending_user') {
    return typeof unit.message.text === 'string' ? unit.message.text : '';
  }
  const content = unit.message.content as { text?: string } | undefined;
  return typeof content?.text === 'string' ? content.text : '';
}

/** First significant assistant text block in an agent turn, if any. Returns
 *  the block text (untruncated) when it meets the significance threshold,
 *  else undefined. Mirrors how `AgentMessage` reads `ContentBlock[]`. */
function firstSignificantProse(
  unit: Extract<HistoricalUnit, { kind: 'agent_turn' }>,
): string | undefined {
  const blocks = unit.agent.content;
  if (!Array.isArray(blocks)) return undefined;
  for (const block of blocks) {
    if (block.type === 'text' && typeof block.text === 'string' && isSignificantText(block.text)) {
      return block.text;
    }
  }
  return undefined;
}

function askChapter(
  member: AgentTurnUnit,
  unitIndex: number,
  { resolutions, pendingAskMessageId }: AskFacts,
): Chapter | null {
  const blocks = member.agent.content;
  if (!Array.isArray(blocks)) return null;
  const calls = blocks.filter((block) => block.type === 'tool_use');
  const [call] = calls;
  if (calls.length !== 1 || call?.name !== 'ask_user_question') return null;

  const messageId = member.agent.message_id;
  const pending = pendingAskMessageId === messageId;
  const result = call.id ? member.toolResultsByUseId.get(call.id) : undefined;
  const accepted = result !== undefined && !(result.content as ToolResultContent).is_error;
  if (!pending && !accepted) return null;

  const input = call.input as { questions?: { question?: string }[] } | undefined;
  return {
    unitIndex,
    kind: 'ask',
    label: input?.questions?.[0]?.question ?? 'Question',
    sequenceId: member.agent.sequence_id,
    target: { kind: 'persisted', messageId, transcriptId: member.agent.conversation_id },
    state: resolutions.get(messageId)?.outcome ?? (pending ? 'pending' : 'closed'),
  };
}

/**
 * Derive the conversation chapters from the already-built historical render
 * units. The `unitIndex` of each chapter is its position in `historicalUnits`,
 * which equals its VirtualTranscript item index.
 */
export function buildConversationChapters(
  historicalUnits: HistoricalUnit[],
  askFacts: AskFacts = NO_ASK_FACTS,
): Chapter[] {
  const chapters: Chapter[] = [];
  let unlistedInput = false;

  historicalUnits.forEach((unit, unitIndex) => {
    switch (unit.kind) {
      case 'user':
      case 'pending_user': {
        // Pending units are local optimistic admissions; server-authored
        // messages carry their own authoritative origin and never use this
        // fallback. Steering status does not change the local API channel.
        const origin: InputOrigin = unit.message.origin
          ?? (unit.kind === 'pending_user' ? { kind: 'user_api' } : { kind: 'unknown_historical' });
        if (!isNavigableInput(origin)) break;
        const text = userText(unit);
        if (text.trim().length === 0) {
          unlistedInput = true;
          break;
        }
        unlistedInput = false;
        chapters.push({
          unitIndex,
          kind: 'prompt',
          label: text,
          sequenceId: unit.kind === 'user' ? unit.message.sequence_id : undefined,
          target: unit.kind === 'user'
            ? { kind: 'persisted', messageId: unit.message.message_id, transcriptId: unit.message.conversation_id }
            : { kind: 'pending' },
          origin,
        });
        break;
      }
      case 'skill': {
        if (isNavigableInput(unit.message.origin ?? { kind: 'unknown_historical' })) unlistedInput = true;
        break;
      }
      case 'continuation': {
        unlistedInput = false;
        chapters.push({
          unitIndex,
          kind: 'boundary',
          label: 'Context boundary',
          sequenceId: unit.message.sequence_id,
          messageId: unit.message.message_id,
          transcriptId: unit.message.conversation_id,
        });
        break;
      }
      case 'agent_turn': {
        const prose = firstSignificantProse(unit);
        if (prose !== undefined) {
          chapters.push({
            unitIndex,
            kind: 'prose',
            label: prose,
            sequenceId: unit.agent.sequence_id,
            target: { kind: 'persisted', messageId: unit.agent.message_id, transcriptId: unit.agent.conversation_id },
            followsUnlistedInput: unlistedInput,
          });
          unlistedInput = false;
        }
        const ask = askChapter(unit, unitIndex, askFacts);
        if (ask) {
          chapters.push(ask);
          unlistedInput = false;
        }
        break;
      }
      case 'tool_only_agent_turn_group': {
        for (const member of agentTurnsInHistoricalUnit(unit)) {
          const ask = askChapter(member, unitIndex, askFacts);
          if (ask) {
            chapters.push(ask);
            unlistedInput = false;
          }
        }
        break;
      }
      // 'skill' and 'system' units are not chapters: skills are command
      // invocations (not prose to navigate to) and system messages are
      // out-of-band notices. They still occupy a slot in historicalUnits,
      // so chapters past them keep correct unitIndex values via forEach.
      default:
        break;
    }
  });

  return chapters;
}
