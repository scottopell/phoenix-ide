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

/** A location the router committed, with the key of its browser history entry. */
export interface RouterLocation extends TrailLocation {
  key: string;
}

export interface TrailStop {
  chat: TrailChat;
  location: TrailLocation;
  /** Keys of the browser history entries made during this visit, oldest first. */
  entries: readonly string[];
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
  /**
   * Forward stops dropped by opening `here`, until the next visit. A link can
   * name the chat already open by an alias that only its redirect resolves;
   * that was not a new visit, so they are put back.
   */
  dropped: readonly TrailStop[];
}

export type TrailDirection = 'back' | 'forward';

const STORAGE_KEY = 'phoenix:conversation-trail';
const MAX_STOPS = 100;
const MAX_ENTRIES = 50;
/** The router gives every page load without a saved key this one. */
const UNKEYED_ENTRY = 'default';
const MOVE_KEY = 'conversationTrailMove';

export const EMPTY_TRAIL: ConversationTrail = { back: [], here: null, forward: [], dropped: [] };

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

function withEntries(stop: TrailStop, ...added: readonly string[]): TrailStop {
  const entries = [...new Set([...stop.entries, ...added])].slice(-MAX_ENTRIES);
  return { ...stop, entries };
}

/** Merges neighbouring stops for one chat, so no press lands on the chat already shown. */
function withoutRepeats(stops: readonly TrailStop[]): TrailStop[] {
  const kept: TrailStop[] = [];
  for (const stop of stops) {
    const last = kept.at(-1);
    if (last && sameChat(last.chat, stop.chat)) kept[kept.length - 1] = withEntries(last, ...stop.entries);
    else kept.push(stop);
  }
  return kept;
}

function settle(trail: ConversationTrail): ConversationTrail {
  const back = withoutRepeats(trail.back);
  const forward = withoutRepeats(trail.forward);
  let { here } = trail;
  const previous = back.at(-1);
  if (here && previous && sameChat(previous.chat, here.chat)) {
    here = { ...here, entries: withEntries(previous, ...here.entries).entries };
    back.pop();
  }
  const next = forward[0];
  if (here && next && sameChat(next.chat, here.chat)) {
    here = withEntries(here, ...next.entries);
    forward.shift();
  }
  return { ...trail, back: back.slice(-MAX_STOPS), here, forward: forward.slice(0, MAX_STOPS) };
}

export function moveTrail(trail: ConversationTrail, direction: TrailDirection): ConversationTrail {
  if (direction === 'back') {
    const target = trail.back.at(-1);
    if (!target) return trail;
    return settle({
      back: trail.back.slice(0, -1),
      here: target,
      forward: trail.here ? [trail.here, ...trail.forward] : trail.forward,
      dropped: [],
    });
  }
  const [target, ...rest] = trail.forward;
  if (!target) return trail;
  return settle({
    back: trail.here ? [...trail.back, trail.here] : trail.back,
    here: target,
    forward: rest,
    dropped: [],
  });
}

/** Moves to the stop that owns a browser history entry, or null when none does. */
function moveToEntry(trail: ConversationTrail, key: string): ConversationTrail | null {
  const owns = (stop: TrailStop | null) => stop?.entries.includes(key) ?? false;
  if (owns(trail.here)) return trail;
  const behind = trail.back.findLastIndex(owns);
  if (behind >= 0) {
    return settle({
      back: trail.back.slice(0, behind),
      here: trail.back[behind]!,
      forward: [...trail.back.slice(behind + 1), ...(trail.here ? [trail.here] : []), ...trail.forward],
      dropped: [],
    });
  }
  const ahead = trail.forward.findIndex(owns);
  if (ahead < 0) return null;
  return settle({
    back: [...trail.back, ...(trail.here ? [trail.here] : []), ...trail.forward.slice(0, ahead)],
    here: trail.forward[ahead]!,
    forward: trail.forward.slice(ahead + 1),
    dropped: [],
  });
}

/** Folds a committed router location into the trail. */
export function observeLocation(
  trail: ConversationTrail,
  { key, ...location }: RouterLocation,
  action: 'PUSH' | 'REPLACE' | 'POP',
): ConversationTrail {
  const chat = trailChat(location.pathname, location.search);
  if (!chat) {
    return trail.here ? settle({ ...trail, back: [...trail.back, trail.here], here: null }) : trail;
  }
  const keys = key === UNKEYED_ENTRY ? [] : [key];
  const showing = (shown: ConversationTrail): ConversationTrail => settle({
    ...shown,
    here: withEntries({ chat, location, entries: shown.here?.entries ?? [] }, ...keys),
  });
  // The stops either side can be the same chat, so only the entry says which
  // visit the browser returned to.
  const returned = action === 'POP' && keys.length > 0 ? moveToEntry(trail, key) : null;
  if (returned) return showing(returned);
  if (trail.here && sameChat(trail.here.chat, chat)) return showing(trail);
  // A redirect to the canonical route renames the current stop; it is not a visit.
  if (trail.here && action === 'REPLACE') {
    const wasAlias = sameChat(trail.back.at(-1)?.chat, chat);
    return showing(wasAlias ? { ...trail, forward: [...trail.dropped, ...trail.forward], dropped: [] } : trail);
  }
  if ((action === 'POP' || !trail.here) && sameChat(trail.back.at(-1)?.chat, chat)) {
    return showing(moveTrail(trail, 'back'));
  }
  if (action === 'POP' && sameChat(trail.forward[0]?.chat, chat)) {
    return showing(moveTrail(trail, 'forward'));
  }
  return showing({
    back: trail.here ? [...trail.back, trail.here] : trail.back,
    here: null,
    forward: [],
    dropped: trail.forward,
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
    dropped: trail.dropped.filter(survives),
  });
}

function parseStop(value: unknown): TrailStop | null {
  const { location, entries } = (value as Partial<TrailStop> | null) ?? {};
  if (typeof location?.pathname !== 'string'
    || typeof location.search !== 'string'
    || typeof location.hash !== 'string') return null;
  const chat = trailChat(location.pathname, location.search);
  return chat && {
    chat,
    location: { ...location, state: location.state ?? null },
    entries: Array.isArray(entries) ? entries.filter((entry) => typeof entry === 'string') : [],
  };
}

export function parseTrail(raw: string | null): ConversationTrail {
  if (!raw) return EMPTY_TRAIL;
  try {
    const value = JSON.parse(raw) as { back?: unknown; here?: unknown; forward?: unknown } | null;
    if (!value || !Array.isArray(value.back) || !Array.isArray(value.forward)) return EMPTY_TRAIL;
    const stops = (list: unknown[]) => list.map(parseStop).filter((stop) => stop !== null);
    return settle({
      back: stops(value.back), here: parseStop(value.here), forward: stops(value.forward), dropped: [],
    });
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
  location: RouterLocation,
  action: 'PUSH' | 'REPLACE' | 'POP',
): void {
  const move = (location.state as Record<string, unknown> | null)?.[MOVE_KEY];
  // Rapid presses step the trail ahead of the router, which can still commit an
  // earlier press's location. Navigation within a chat copies the state, so a
  // stale mark on the current chat is not such a location.
  if (action === 'PUSH' && move !== undefined && move !== latestMove
    && !sameChat(current.here?.chat, trailChat(location.pathname, location.search) ?? undefined)) return;
  const { pathname, search, hash, state, key } = location;
  commit(observeLocation(current, { pathname, search, hash, state, key }, action));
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
