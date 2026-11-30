// Scroll-spy rule for the conversation navigation surface.
//
// Pure mapping from virtual transcript's visible item range to the key of the
// active chapter. Kept in its own module so the component file only
// exports the component (react-refresh) and the rule stays unit-testable in
// isolation.

import type { VirtualTranscriptRange } from './VirtualTranscript';
import { chapterKey, type Chapter } from '../conversation/conversationChapters';

/**
 * Resolve the active chapter (scroll-spy) from virtual transcript's visible item range.
 * Table-of-contents semantics: the active chapter is the deepest one whose
 * heading sits at or above the top of the viewport. The first chapter of a
 * unit heads it (`unitIndex <= startIndex`); a later chapter of the same unit
 * sits below that heading, so it qualifies only once the unit is above the top
 * (`unitIndex < startIndex`). When the user is scrolled above the first
 * chapter, fall back to the first chapter that is at least partially visible
 * (`unitIndex <= endIndex`). Exactly one chapter is active, or null when none
 * is in range.
 */
export function resolveActiveChapterKey(
  chapters: Chapter[],
  range: VirtualTranscriptRange,
): string | null {
  let atOrAboveTop: Chapter | null = null;
  let firstVisible: Chapter | null = null;
  let previousUnitIndex: number | null = null;
  for (const chapter of chapters) {
    const headsUnit = chapter.unitIndex !== previousUnitIndex;
    previousUnitIndex = chapter.unitIndex;
    if (headsUnit ? chapter.unitIndex <= range.startIndex : chapter.unitIndex < range.startIndex) {
      atOrAboveTop = chapter;
    }
    if (firstVisible === null && chapter.unitIndex <= range.endIndex) {
      firstVisible = chapter;
    }
  }
  const active = atOrAboveTop ?? firstVisible;
  return active ? chapterKey(active) : null;
}
