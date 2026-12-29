import { useState, useCallback, useRef, useEffect } from 'react';
import { generateUUID } from '../utils/uuid';
import type { ChatExpansionPolicy, FileAttachment, ImageData, InputOrigin, QueuedSteeringMessage } from '../api';

/**
 * A queued message is either:
 * - `pending`: the client has attempted (or will attempt) to send it, and it
 *   has not yet been echoed back by the server. Rendered in the message list.
 * - `failed`: the POST was rejected. Rendered in the input area with retry UI.
 * - `accepted`: a direct POST succeeded; the authoritative echo is pending.
 * - `steering_queued`: the POST succeeded but the server queued the message
 *   because the conversation was busy. Rendered in the message list with a
 *   "Queued" indicator and a cancel button.
 *
 * "Sent" is NOT a state stored here — it is derived by comparing `localId`
 * against `atom.messages[*].message_id`. Once the server echoes the message,
 * the consumer filters it out of the rendered pending list automatically.
 */
export type MessageStatus =
  | 'pending'
  | 'accepted'
  | 'failed'
  | 'steering_queued'
  | 'recoverable_inconsistency';

export interface QueuedMessage {
  localId: string;
  /** Owning conversation (`LocalQueueEntry.scope.conversation_id` in the spec). */
  conversationId: string;
  expansionPolicy?: ChatExpansionPolicy;
  text: string;
  images: ImageData[];
  files?: FileAttachment[];
  /** Trusted origin assigned when the local API boundary accepts the send. */
  origin?: InputOrigin;
  timestamp: number;
  status: MessageStatus;
  /** Last authoritative phase-event sequence before steering acceptance. */
  acceptedAfterEventSeq?: number;
}

/** The exact data needed to render a not-yet-delivered user bubble. */
export interface PendingUserMessage {
  expansionPolicy?: ChatExpansionPolicy;
  localId: string;
  origin?: InputOrigin;
  text: string;
  images: ImageData[];
  files?: FileAttachment[];
  status: MessageStatus;
}

/**
 * Derive the list of pending messages to render in the conversation:
 * queue entries with status `pending` whose `localId` has NOT yet appeared
 * as an authoritative message identity. Direct turns use a target-scoped
 * canonical ID (`conversation_id:localId`) while legacy/steering messages use
 * `localId` directly, so both forms deterministically acknowledge the queue.
 */
export function derivePendingMessages(
  queuedMessages: QueuedMessage[],
  serverMessageIds: Iterable<string>,
): QueuedMessage[] {
  const serverIds = new Set(serverMessageIds);
  return queuedMessages.filter(
    (q) => (
      q.status === 'pending'
      || q.status === 'accepted'
      || q.status === 'steering_queued'
    ) && !serverIds.has(q.localId)
      && !serverIds.has(`${q.conversationId}:${q.localId}`),
  );
}

/** Merge local optimistic bubbles with the authoritative server queue.
 * Accepted direct turns precede the steering queue; authoritative steering
 * entries keep durable FIFO order; not-yet-accepted local sends follow them. */
export function deriveDisplayedPendingMessages(
  localPendingMessages: PendingUserMessage[],
  steeringMessages: QueuedSteeringMessage[],
  conversationArchived: boolean,
): PendingUserMessage[] {
  if (conversationArchived) return [];
  const authoritativeIds = new Set(
    steeringMessages.map((message) => message.message_id),
  );
  const renderAuthoritative = (message: QueuedSteeringMessage): PendingUserMessage => ({
    localId: message.message_id,
    origin: message.origin ?? { kind: 'unknown_historical' },
    text: message.text,
    images: message.images,
    files: message.files,
    status: 'steering_queued',
  });
  const unmatchedLocal = localPendingMessages
    .filter((message) => !authoritativeIds.has(message.localId))
    // Local optimistic entries are admitted by this client through the user
    // API boundary. Do not let a missing legacy field turn steering into an
    // historical server-originated input; authoritative queue entries above
    // retain the server's exact origin, including unknown_historical.
    .map((message) => ({ ...message, origin: message.origin ?? { kind: 'user_api' as const } }));
  return [
    ...unmatchedLocal.filter((message) => message.status === 'accepted'),
    ...steeringMessages.map(renderAuthoritative),
    ...unmatchedLocal.filter((message) => message.status !== 'accepted'),
  ];
}

/**
 * Derive the list of failed messages to render in the input area.
 */
export function deriveFailedMessages(queuedMessages: QueuedMessage[]): QueuedMessage[] {
  return queuedMessages.filter(
    (q) => q.status === 'failed' || q.status === 'recoverable_inconsistency',
  );
}

interface UseMessageQueueReturn {
  /** All queued messages (pending or failed). Caller derives which to render where. */
  queuedMessages: QueuedMessage[];
  /** Add a new pending message to the queue. */
  enqueue: (text: string, images?: ImageData[], files?: FileAttachment[], expansionPolicy?: ChatExpansionPolicy) => QueuedMessage;
  /** Mark a message as failed. */
  markFailed: (localId: string) => void;
  /** Mark a direct message as accepted while awaiting its authoritative echo. */
  markAccepted: (localId: string, acceptedAfterEventSeq: number) => void;
  /** Mark a message as steering_queued (server accepted but deferred). */
  markSteeringQueued: (localId: string, acceptedAfterEventSeq: number) => void;
  /** Accepted entry is absent after authoritative idle reconciliation. */
  markRecoverableInconsistency: (localId: string) => void;
  /** Remove entries now present in authoritative server history. */
  reconcileAuthoritative: (serverMessageIds: Iterable<string>) => void;
  /** Retry a failed message (transitions failed → pending). */
  retry: (localId: string) => void;
  /** Dismiss a message without retrying. Used for explicit user actions. */
  dismiss: (localId: string) => void;
}

const STORAGE_PREFIX = 'phoenix:queue:';

function loadQueueFromStorage(conversationId: string | undefined): QueuedMessage[] {
  if (!conversationId) return [];
  try {
    const stored = localStorage.getItem(STORAGE_PREFIX + conversationId);
    if (!stored) return [];
    const parsed = JSON.parse(stored) as QueuedMessage[];
    // Keep only entries tagged for this conversation; drop foreign-tagged and
    // untagged rows (spec rule RehydrateQueueForConversationOnly).
    return parsed
      .filter((m) => m.conversationId === conversationId)
      // Optimistic sends cross a reload before the server can echo them. The
      // local admission boundary is the trusted source for their channel.
      .map((m) => ({ ...m, origin: m.origin ?? { kind: 'user_api' as const } }));
  } catch (error) {
    console.warn('Error reading message queue from localStorage:', error);
    return [];
  }
}

/**
 * Hook for managing a queue of messages the client has sent but the server
 * has not yet echoed. Messages persist to localStorage and survive page
 * refresh.
 *
 * Design: "sent" is not stored as a status. The consumer derives the rendered
 * pending list by filtering out `queuedMessages` whose `localId` appears in
 * `atom.messages[*].message_id` — the server uses the client's `localId` as
 * the canonical message id, so the join is deterministic. This eliminates
 * the timing gap between POST-success and SSE-echo that previously required
 * a reconciliation effect (task 02673 → 02676).
 */
export function useMessageQueue(conversationId: string | undefined): UseMessageQueueReturn {
  const storageKey = conversationId ? STORAGE_PREFIX + conversationId : null;

  // In-render reset on conversationId change. The previous `useEffect`-based
  // reload committed the prior conversation's queue for one frame on
  // *returning* navigation (visit A → visit B → return to A): the render under
  // the new `conversationId` ran before the effect, so derived pending bubbles
  // from A briefly appeared in B's view. Reading storage during render — and
  // bumping a tracked-scope sentinel before returning — keeps state and props
  // in lockstep without a commit gap.
  const [messages, setMessages] = useState<QueuedMessage[]>(() =>
    loadQueueFromStorage(conversationId),
  );
  const [trackedConversationId, setTrackedConversationId] = useState<string | undefined>(conversationId);

  // Latest active conversation, read by mutations to tell whether they still
  // own the rendered view (see `updateMessages`).
  const activeConversationIdRef = useRef(conversationId);
  useEffect(() => {
    activeConversationIdRef.current = conversationId;
  }, [conversationId]);

  let currentMessages = messages;
  if (trackedConversationId !== conversationId) {
    setTrackedConversationId(conversationId);
    currentMessages = loadQueueFromStorage(conversationId);
    setMessages(currentMessages);
  }

  // Save to localStorage
  const saveToStorage = useCallback((msgs: QueuedMessage[]) => {
    if (!storageKey) return;
    try {
      if (msgs.length === 0) {
        localStorage.removeItem(storageKey);
      } else {
        localStorage.setItem(storageKey, JSON.stringify(msgs));
      }
    } catch (error) {
      console.warn('Error saving message queue to localStorage:', error);
    }
  }, [storageKey]);

  // Read the "previous" queue from this conversation's own key rather than
  // shared React state, so a mutation can only ever touch its own
  // conversation's queue (spec rule RehydrateQueueForConversationOnly).
  //
  // Persist always, but reflect into the shared rendered state only while this
  // conversation is still the active one. A stale async callback bound to a
  // prior conversation (e.g. a POST that resolves after navigation) must update
  // its own stored queue without pushing it into the current conversation's view.
  const updateMessages = useCallback((updater: (prev: QueuedMessage[]) => QueuedMessage[]) => {
    if (!conversationId) return;
    const next = updater(loadQueueFromStorage(conversationId));
    saveToStorage(next);
    if (activeConversationIdRef.current === conversationId) {
      setMessages(next);
    }
  }, [conversationId, saveToStorage]);

  // Add a new message to the queue. Callers gate sending on an active
  // conversation; the guard keeps the spec invariant (conversation_id != "")
  // true by construction rather than stamping an empty sentinel.
  const enqueue = useCallback((text: string, images: ImageData[] = [], files: FileAttachment[] = [], expansionPolicy?: ChatExpansionPolicy): QueuedMessage => {
    if (!conversationId) throw new Error('enqueue requires an active conversation');
    const msg: QueuedMessage = {
      localId: generateUUID(),
      conversationId,
      ...(expansionPolicy === undefined ? {} : { expansionPolicy }),
      text,
      images,
      files,
      timestamp: Date.now(),
      status: 'pending',
      origin: { kind: 'user_api' },
    };
    updateMessages(prev => [...prev, msg]);
    return msg;
  }, [updateMessages, conversationId]);

  // Mark a message as failed
  const markFailed = useCallback((localId: string) => {
    updateMessages(prev =>
      prev.map(m =>
        m.localId === localId ? { ...m, status: 'failed' as const } : m
      )
    );
  }, [updateMessages]);

  const markAccepted = useCallback((localId: string, acceptedAfterEventSeq: number) => {
    updateMessages(prev =>
      prev.map(m =>
        m.localId === localId
          ? { ...m, status: 'accepted' as const, acceptedAfterEventSeq }
          : m
      )
    );
  }, [updateMessages]);

  // Mark a message as steering_queued (server accepted but deferred)
  const markSteeringQueued = useCallback((localId: string, acceptedAfterEventSeq: number) => {
    updateMessages(prev =>
      prev.map(m =>
        m.localId === localId
          ? { ...m, status: 'steering_queued' as const, acceptedAfterEventSeq }
          : m
      )
    );
  }, [updateMessages]);

  const markRecoverableInconsistency = useCallback((localId: string) => {
    updateMessages(prev =>
      prev.map(m =>
        m.localId === localId ? { ...m, status: 'recoverable_inconsistency' as const } : m
      )
    );
  }, [updateMessages]);

  const reconcileAuthoritative = useCallback((serverMessageIds: Iterable<string>) => {
    const ids = new Set(serverMessageIds);
    if (ids.size === 0) return;
    updateMessages(prev => prev.filter(m =>
      !ids.has(m.localId) && !ids.has(`${m.conversationId}:${m.localId}`)
    ));
  }, [updateMessages]);

  // Retry a failed message (flip back to pending; the send effect picks it up)
  const retry = useCallback((localId: string) => {
    updateMessages(prev =>
      prev.map(m =>
        m.localId === localId ? { ...m, status: 'pending' as const } : m
      )
    );
  }, [updateMessages]);

  // Dismiss a message (remove without retrying)
  const dismiss = useCallback((localId: string) => {
    updateMessages(prev => prev.filter(m => m.localId !== localId));
  }, [updateMessages]);

  return {
    queuedMessages: currentMessages,
    enqueue,
    markFailed,
    markAccepted,
    markSteeringQueued,
    markRecoverableInconsistency,
    reconcileAuthoritative,
    retry,
    dismiss,
  };
}
