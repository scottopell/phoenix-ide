import { beforeEach, describe, expect, it } from 'vitest';
import {
  EMPTY_TRAIL,
  forgetTrailReferences,
  moveTrail,
  observeLocation,
  parseTrail,
  recordTrailLocation,
  reloadConversationTrailForTests,
  resetConversationTrailForTests,
  stepConversationTrail,
  trailChat,
  withoutReferences,
  type ConversationTrail,
  type RouterLocation,
} from './conversationTrail';

let entry = 0;
const at = (href: string, state: unknown = null, key = `entry-${++entry}`): RouterLocation => {
  const url = new URL(href, 'http://phoenix.test');
  return { pathname: url.pathname, search: url.search, hash: url.hash, state, key };
};
const visit = (...hrefs: string[]) => hrefs.reduce(
  (trail, href) => observeLocation(trail, at(href), 'PUSH'),
  EMPTY_TRAIL,
);
const walk = (trail: ConversationTrail, direction: 'back' | 'forward') => {
  const seen: string[] = [];
  for (let next = moveTrail(trail, direction); next !== trail; next = moveTrail(trail, direction)) {
    seen.push(next.here!.location.pathname);
    trail = next;
  }
  return seen;
};

describe('conversation trail', () => {
  it('replays every visit in order, and forward retraces it', () => {
    const trail = visit('/c/z', '/c/a', '/c/b', '/c/a', '/c/b', '/c/c');
    expect(walk(trail, 'back')).toEqual(['/c/b', '/c/a', '/c/b', '/c/a', '/c/z']);
    expect(walk(moveTrail(moveTrail(trail, 'back'), 'back'), 'forward')).toEqual(['/c/b', '/c/c']);
  });

  it('drops the forward stops when a new chat is opened', () => {
    const trail = observeLocation(moveTrail(visit('/c/a', '/c/b'), 'back'), at('/c/c'), 'PUSH');
    expect(trail.forward).toEqual([]);
    expect(walk(trail, 'back')).toEqual(['/c/a']);
  });

  it('keeps one stop for jumps inside a chat and returns to the last position', () => {
    const trail = visit('/c/a', '/c/a#message-1', '/c/a#message-2', '/c/b');
    expect(trail.back).toHaveLength(1);
    expect(moveTrail(trail, 'back').here?.location.hash).toBe('#message-2');
  });

  it('stops at Ember but not at other pages', () => {
    const trail = visit('/', '/c/a', '/global', '/global/g1', '/usage', '/c/b');
    expect(walk(trail, 'back')).toEqual(['/global/g1', '/c/a']);
    expect(trailChat('/usage', '')).toBeNull();
  });

  it('returns from another page to the chat just left, keeping forward', () => {
    const left = observeLocation(moveTrail(visit('/c/a', '/c/b', '/c/c'), 'back'), at('/usage'), 'PUSH');
    const returned = moveTrail(left, 'back');
    expect(returned.here?.location.pathname).toBe('/c/b');
    expect(walk(returned, 'forward')).toEqual(['/c/c']);
  });

  it('treats a canonical redirect as the same visit', () => {
    let trail = visit('/c/a', '/c/b-row-id');
    trail = observeLocation(trail, at('/c/b'), 'REPLACE');
    expect(trail.here?.chat).toEqual({ kind: 'conversation', reference: 'b' });
    expect(walk(trail, 'back')).toEqual(['/c/a']);
  });

  it('merges an alias of the chat already open once it redirects', () => {
    const trail = observeLocation(visit('/c/a', '/c/b', '/c/b-row-id'), at('/c/b'), 'REPLACE');
    expect(walk(trail, 'back')).toEqual(['/c/a']);
  });

  it('restores the forward stops when a link proves to be an alias of the open chat', () => {
    const atB = moveTrail(visit('/c/a', '/c/b', '/c/c'), 'back');
    const linked = observeLocation(atB, at('/transcript?source_transcript=b-row-id'), 'PUSH');
    const resolved = observeLocation(linked, at('/c/b?source_transcript=b-row-id'), 'REPLACE');
    expect(walk(resolved, 'forward')).toEqual(['/c/c']);
    expect(walk(resolved, 'back')).toEqual(['/c/a']);

    const elsewhere = observeLocation(linked, at('/c/d'), 'REPLACE');
    expect(elsewhere.forward).toEqual([]);
    expect(walk(elsewhere, 'back')).toEqual(['/c/b', '/c/a']);
  });

  it('follows browser history between repeated visits to one chat', () => {
    const [first, second, third] = [at('/c/a'), at('/c/b'), at('/c/a')];
    const trail = [first, second, third].reduce((t, l) => observeLocation(t, l, 'PUSH'), EMPTY_TRAIL);
    const back = observeLocation(trail, second, 'POP');
    const newest = observeLocation(back, third, 'POP');
    expect(walk(newest, 'back')).toEqual(['/c/b', '/c/a']);
    expect(newest.forward).toEqual([]);
    const oldest = observeLocation(newest, first, 'POP');
    expect(oldest.back).toEqual([]);
    expect(walk(oldest, 'forward')).toEqual(['/c/b', '/c/a']);
  });

  it('follows browser history to an earlier position inside a visit', () => {
    const start = at('/c/a');
    let trail = observeLocation(EMPTY_TRAIL, start, 'PUSH');
    for (const href of ['/c/a#message-1', '/c/b', '/c/c']) trail = observeLocation(trail, at(href), 'PUSH');
    trail = observeLocation(trail, start, 'POP');
    expect(trail.back).toEqual([]);
    expect(trail.here?.location.hash).toBe('');
    expect(walk(trail, 'forward')).toEqual(['/c/b', '/c/c']);
  });

  it('follows browser back and forward', () => {
    const back = observeLocation(visit('/c/a', '/c/b'), at('/c/a'), 'POP');
    expect(back.back).toEqual([]);
    expect(walk(back, 'forward')).toEqual(['/c/b']);
    expect(observeLocation(back, at('/c/b'), 'POP').forward).toEqual([]);
  });

  it('forgets deleted chats without leaving a repeated stop', () => {
    const trail = withoutReferences(visit('/c/a', '/c/b', '/c/a', '/c/c'), new Set(['b']));
    expect(walk(trail, 'back')).toEqual(['/c/a']);
  });

  it('ignores malformed storage', () => {
    for (const raw of [null, '{', 'null', '[]', '{"back":[1,null,{}],"here":3,"forward":[]}']) {
      expect(parseTrail(raw)).toEqual(EMPTY_TRAIL);
    }
  });
});

describe('conversation trail store', () => {
  beforeEach(() => {
    sessionStorage.clear();
    resetConversationTrailForTests();
  });

  it('survives a reload', () => {
    for (const href of ['/c/a', '/c/b']) recordTrailLocation(at(href), 'PUSH');
    reloadConversationTrailForTests();
    recordTrailLocation(at('/c/b'), 'POP');
    expect(stepConversationTrail('back')?.pathname).toBe('/c/a');
    expect(stepConversationTrail('back')).toBeNull();
  });

  it('ignores a superseded location during rapid presses', () => {
    for (const href of ['/c/a', '/c/b', '/c/c']) recordTrailLocation(at(href), 'PUSH');
    const first = stepConversationTrail('back')!;
    const second = stepConversationTrail('back')!;
    recordTrailLocation({ ...first, key: 'first' }, 'PUSH');
    recordTrailLocation({ ...second, key: 'second' }, 'PUSH');
    expect(stepConversationTrail('forward')?.pathname).toBe('/c/b');
    expect(stepConversationTrail('forward')?.pathname).toBe('/c/c');
  });

  it('keeps router state such as the Ember return link', () => {
    recordTrailLocation(at('/c/a', { conversationReturnOrigin: 'x' }), 'PUSH');
    recordTrailLocation(at('/c/b'), 'PUSH');
    expect(stepConversationTrail('back')?.state).toMatchObject({ conversationReturnOrigin: 'x' });
  });

  it('forgets by reference', () => {
    for (const href of ['/c/a', '/c/b']) recordTrailLocation(at(href), 'PUSH');
    forgetTrailReferences(['a']);
    expect(stepConversationTrail('back')).toBeNull();
  });
});
