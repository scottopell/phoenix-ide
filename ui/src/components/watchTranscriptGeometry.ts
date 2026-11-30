/** Calls `onChange` in one animation frame after anything that can move text in
 *  the transcript: its DOM, the size of its content, rows, spacers or margin
 *  slot, scrolling, or the viewport. */
export function watchTranscriptGeometry(onChange: () => void): () => void {
  let frame = 0;
  let observed = new Set<Element>();
  const schedule = () => { if (!frame) frame = requestAnimationFrame(run); };
  const resize = new ResizeObserver(schedule);
  const run = () => {
    frame = 0;
    const transcript = document.getElementById('messages');
    const inner = transcript?.querySelector('.virtual-transcript__inner');
    const next = new Set<Element>([document.body]);
    if (transcript) next.add(transcript);
    // Spacers included: they move rows without changing the content's height.
    if (inner) for (const element of [inner, ...inner.children]) next.add(element);
    for (const element of observed) if (!next.has(element)) resize.unobserve(element);
    for (const element of next) if (!observed.has(element)) resize.observe(element);
    observed = next;
    onChange();
  };
  // document.body, not #messages: a remounted transcript must not escape observation.
  const mutations = new MutationObserver(schedule);
  mutations.observe(document.body, { subtree: true, childList: true, characterData: true });
  document.addEventListener('scroll', schedule, true);
  window.addEventListener('resize', schedule);
  window.visualViewport?.addEventListener('resize', schedule);
  run();
  return () => {
    cancelAnimationFrame(frame);
    mutations.disconnect();
    resize.disconnect();
    document.removeEventListener('scroll', schedule, true);
    window.removeEventListener('resize', schedule);
    window.visualViewport?.removeEventListener('resize', schedule);
  };
}
