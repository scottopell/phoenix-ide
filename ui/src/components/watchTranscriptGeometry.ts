import type { ReactionSource } from '../conversation/InlineReactionStore';
import { restoreReactionRange } from './reactionRange';

/** Finds a passage, at most once per pass for all listeners. */
export type ResolvePassage = (source: ReactionSource) => Range | null;
type Listener = (resolve: ResolvePassage) => void;

const listeners = new Set<Listener>();
let stop: (() => void) | null = null;
let observe: () => void = () => {};

function startPass(): ResolvePassage {
  const found = new Map<ReactionSource, Range | null>();
  return source => {
    const known = found.get(source);
    if (known !== undefined) return known;
    const range = restoreReactionRange(source);
    found.set(source, range);
    return range;
  };
}

function start(): () => void {
  let frame = 0;
  let observed = new Set<Element>();
  const run = () => {
    frame = 0;
    observe();
    const resolve = startPass();
    for (const listener of [...listeners]) if (listeners.has(listener)) listener(resolve);
  };
  const schedule = () => { if (!frame) frame = requestAnimationFrame(run); };
  const resize = new ResizeObserver(schedule);
  observe = () => {
    const transcript = document.getElementById('messages');
    const inner = transcript?.querySelector('.virtual-transcript__inner');
    const next = new Set<Element>([document.body]);
    if (transcript) next.add(transcript);
    // Spacers included: they move rows without changing the content's height.
    if (inner) for (const element of [inner, ...inner.children]) next.add(element);
    for (const element of observed) if (!next.has(element)) resize.unobserve(element);
    for (const element of next) if (!observed.has(element)) resize.observe(element);
    observed = next;
  };
  // document.body, not #messages: a remounted transcript must not escape observation.
  const mutations = new MutationObserver(schedule);
  mutations.observe(document.body, { subtree: true, childList: true, characterData: true });
  document.addEventListener('scroll', schedule, true);
  window.addEventListener('resize', schedule);
  window.visualViewport?.addEventListener('resize', schedule);
  window.visualViewport?.addEventListener('scroll', schedule);
  return () => {
    cancelAnimationFrame(frame);
    mutations.disconnect();
    resize.disconnect();
    document.removeEventListener('scroll', schedule, true);
    window.removeEventListener('resize', schedule);
    window.visualViewport?.removeEventListener('resize', schedule);
    window.visualViewport?.removeEventListener('scroll', schedule);
  };
}

/** Calls `onChange` now, and in one animation frame after anything that can move
 *  text in the transcript: its DOM, the size of its content, rows, spacers or
 *  margin slot, scrolling, or the viewport. All listeners share one pass. */
export function watchTranscriptGeometry(onChange: Listener): () => void {
  stop ??= start();
  listeners.add(onChange);
  observe();
  onChange(startPass());
  return () => {
    listeners.delete(onChange);
    if (listeners.size > 0) return;
    stop?.();
    stop = null;
  };
}
