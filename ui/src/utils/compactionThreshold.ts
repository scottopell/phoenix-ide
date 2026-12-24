/** Where a conversation compacts when nothing lower is configured. */
export function defaultCompactionThreshold(contextWindow: number): number {
  return Math.floor(contextWindow * 0.9);
}

export function compactionThreshold(contextWindow: number, configured: number | undefined): number {
  const fallback = defaultCompactionThreshold(contextWindow);
  return Math.min(configured ?? fallback, fallback);
}

/** Factor that maps window usage onto cutoffs tuned for the default threshold. */
export function compactionPressureScale(contextWindow: number, configured: number | undefined): number {
  const threshold = compactionThreshold(contextWindow, configured);
  return threshold > 0 ? defaultCompactionThreshold(contextWindow) / threshold : 1;
}
