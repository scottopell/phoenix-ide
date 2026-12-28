import { useSyncExternalStore } from 'react';
import { isCoordinatorRoute } from '../desktopRouteReference';
import { decodedRouteReference, transcriptSelector } from '../transcriptReference';

/** The chat a route shows. Ember is one chat whichever transcript its path names. */
export type TrailChat = { kind: 'ember' } | { kind: 'conversation'; reference: string };

export interface TrailLocation {
  pathname: string;
  search: string;
  hash: string;
  state: unknown;
}

export interface TrailStop {
  chat: TrailChat;
  location: TrailLocation;
}

/**
 * The chats visited in this tab. `here` is null on a page that is not a chat,
 * where the chat just left is the last stop of `back`. `forward` starts with
 * the nearest stop.
 */
export interface ConversationTrail {
  back: readonly TrailStop[];
  here: TrailStop | null;
  forward: readonly TrailStop[];
}

export type TrailDirection = 'back' | 'forward';

const STORAGE_KEY = 'phoenix:conversation-trail';
const MAX_STOPS = 100;
const MOVE_KEY = 'conversationTrailMove';

export const EMPTY_TRAIL: ConversationTrail = { back: [], here: null, forward: [] };

export function trailChat(pathname: string, search: string): TrailChat | null {
  if (isCoordinatorRoute(pathname)) return { kind: 'ember' };
  if (/^\/transcript\/?$/.test(pathname)) {
    const selector = transcriptSelector(search);
    return selector.kind === 'transcript' ? { kind: 'conversation', reference: selector.id } : null;
  }
  if (!/^\/(?:c|product-conversations|chains)\/[^/]+\/?$/.test(pathname)) return null;
  const reference = decodedRouteReference(pathname);
  return reference === undefined ? null : { kind: 'conversation', reference };
}

function sameChat(a: TrailChat | undefined, b: TrailChat | undefined): boolean {
  if (!a || !b) return false;
  if (a.kind === 'ember' || b.kind === 'ember') return a.kind === b.kind;
  return a.reference === b.reference;
}

/** Drops a stop that repeats the one before it, so no press lands on the chat already shown. */
function withoutRepeats(stops: readonly TrailStop[], boundary?: TrailStop | null): TrailStop[] {
  const kept: TrailStop[] = [];
  for (const stop of stops) {
    if (!sameChat((kept.at(-1) ?? boundary ?? undefined)?.chat, stop.chat)) kept.push(stop);
  }
  return kept;
}

function settle(trail: ConversationTrail): ConversationTrail {
  let back = withoutRepeats(trail.back);
  if (trail.here && sameChat(back.at(-1)?.chat, trail.here.chat)) back = back.slice(0, -1);
  const forward = withoutRepeats(trail.forward, trail.here);
  return { back: back.slice(-MAX_STOPS), here: trail.here, forward: forward.slice(0, MAX_STOPS) };
}

export function moveTrail(trail: ConversationTrail, direction: TrailDirection): ConversationTrail {
  if (direction === 'back') {
    const target = trail.back.at(-1);
    if (!target) return trail;
    return settle({
      back: trail.back.slice(0, -1),
      here: target,
      forward: trail.here ? [trail.here, ...trail.forward] : trail.forward,
    });
  }
  const [target, ...rest] = trail.forward;
  if (!target) return trail;
  return settle({
    back: trail.here ? [...trail.back, trail.here] : trail.back,
    here: target,
    forward: rest,
  });
}

/** Folds a committed router location into the trail. */
export function observeLocation(
  trail: ConversationTrail,
  location: TrailLocation,
  action: 'PUSH' | 'REPLACE' | 'POP',
): ConversationTrail {
  const chat = trailChat(location.pathname, location.search);
  if (!chat) {
    return trail.here ? settle({ ...trail, back: [...trail.back, trail.here], here: null }) : trail;
  }
  const stop: TrailStop = { chat, location };
  // A redirect to the canonical route renames the current stop; it is not a visit.
  if (trail.here && (sameChat(trail.here.chat, chat) || action === 'REPLACE')) {
    return settle({ ...trail, here: stop });
  }
  if ((action === 'POP' || !trail.here) && sameChat(trail.back.at(-1)?.chat, chat)) {
    return { ...moveTrail(trail, 'back'), here: stop };
  }
  if (action === 'POP' && sameChat(trail.forward[0]?.chat, chat)) {
    return { ...moveTrail(trail, 'forward'), here: stop };
  }
  return settle({
    back: trail.here ? [...trail.back, trail.here] : trail.back,
    here: stop,
    forward: [],
  });
}

export function withoutReferences(
  trail: ConversationTrail,
  references: ReadonlySet<string>,
): ConversationTrail {
  const survives = (stop: TrailStop) => (
    stop.chat.kind === 'ember' || !references.has(stop.chat.reference)
  );
  return settle({
    back: trail.back.filter(survives),
    here: trail.here && survives(trail.here) ? trail.here : null,
    forward: trail.forward.filter(survives),
  });
}

function parseStop(value: unknown): TrailStop | null {
  const location = (value as Partial<TrailStop> | null)?.location;
  if (typeof location?.pathname !== 'string'
    || typeof location.search !== 'string'
    || typeof location.hash !== 'string') return null;
  const chat = trailChat(location.pathname, location.search);
  return chat && { chat, location: { ...location, state: location.state ?? null } };
}

export function parseTrail(raw: string | null): ConversationTrail {
  if (!raw) return EMPTY_TRAIL;
  try {
    const value = JSON.parse(raw) as { back?: unknown; here?: unknown; forward?: unknown } | null;
    if (!value || !Array.isArray(value.back) || !Array.isArray(value.forward)) return EMPTY_TRAIL;
    const stops = (list: unknown[]) => list.map(parseStop).filter((stop) => stop !== null);
    return settle({ back: stops(value.back), here: parseStop(value.here), forward: stops(value.forward) });
  } catch {
    return EMPTY_TRAIL;
  }
}

function readStoredTrail(): ConversationTrail {
  try {
    return parseTrail(sessionStorage.getItem(STORAGE_KEY));
  } catch {
    return EMPTY_TRAIL;
  }
}

let current = readStoredTrail();
let latestMove = 0;
const listeners = new Set<() => void>();

function commit(next: ConversationTrail): void {
  if (next === current) return;
  current = next;
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    // Storage unavailable or full: the trail still works until reload.
  }
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function useConversationTrail(): ConversationTrail {
  return useSyncExternalStore(subscribe, () => current);
}

/** Steps the trail and returns where to navigate, or null when that end is reached. */
export function stepConversationTrail(direction: TrailDirection): TrailLocation | null {
  const next = moveTrail(current, direction);
  if (next === current || !next.here) return null;
  latestMove += 1;
  commit(next);
  const { location } = next.here;
  const state = typeof location.state === 'object' ? location.state : null;
  return { ...location, state: { ...state, [MOVE_KEY]: latestMove } };
}

export function recordTrailLocation(
  location: TrailLocation,
  action: 'PUSH' | 'REPLACE' | 'POP',
): void {
  const move = (location.state as Record<string, unknown> | null)?.[MOVE_KEY];
  // Rapid presses step the trail ahead of the router, which can still commit an
  // earlier press's location. Navigation within a chat copies the state, so a
  // stale mark on the current chat is not such a location.
  if (action === 'PUSH' && move !== undefined && move !== latestMove
    && !sameChat(current.here?.chat, trailChat(location.pathname, location.search) ?? undefined)) return;
  const { pathname, search, hash, state } = location;
  commit(observeLocation(current, { pathname, search, hash, state }, action));
}

export function forgetTrailReferences(references: Iterable<string>): void {
  commit(withoutReferences(current, new Set(references)));
}

export function resetConversationTrailForTests(): void {
  latestMove = 0;
  commit(EMPTY_TRAIL);
}

export function reloadConversationTrailForTests(): void {
  latestMove = 0;
  current = readStoredTrail();
}
