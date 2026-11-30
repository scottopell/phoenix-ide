// Unit tests for resolveActiveChapterKey — the scroll-spy rule that maps
// VirtualTranscript's visible item range to the active chapter's key.

import { describe, it, expect } from 'vitest';
import { resolveActiveChapterKey } from './conversationNavSpy';
import type { Chapter } from '../conversation/conversationChapters';

function chapter(unitIndex: number): Chapter {
  return { unitIndex, kind: 'prompt', target: { kind: 'persisted', messageId: `message-${unitIndex}`, transcriptId: 'test' }, label: `c${unitIndex}`, sequenceId: unitIndex };
}

describe('resolveActiveChapterKey', () => {
  const chapters = [chapter(0), chapter(3), chapter(7), chapter(12)];

  it('returns null when there are no chapters', () => {
    expect(resolveActiveChapterKey([], { startIndex: 0, endIndex: 5 })).toBeNull();
  });

  it('picks the deepest chapter at or above the top of the viewport', () => {
    // Top of viewport is item 8: chapters 0,3,7 are at/above it; 7 is deepest.
    expect(resolveActiveChapterKey(chapters, { startIndex: 8, endIndex: 11 })).toBe('message-7');
  });

  it('treats a chapter exactly at the top as active', () => {
    expect(resolveActiveChapterKey(chapters, { startIndex: 3, endIndex: 6 })).toBe('message-3');
  });

  it('falls back to the first visible chapter when scrolled above all of them', () => {
    // start=0 sits above chapter 3; only chapter 0 is at/above the top.
    expect(resolveActiveChapterKey(chapters, { startIndex: 0, endIndex: 2 })).toBe('message-0');
  });

  it('falls back to the first partially-visible chapter when none is above the top', () => {
    const later = [chapter(5), chapter(9)];
    // Viewport spans items 2..6: no chapter is <= start(2), but chapter 5 is
    // <= end(6) and thus partially visible.
    expect(resolveActiveChapterKey(later, { startIndex: 2, endIndex: 6 })).toBe('message-5');
  });

  it('returns null when every chapter is below the viewport', () => {
    const later = [chapter(20), chapter(25)];
    expect(resolveActiveChapterKey(later, { startIndex: 2, endIndex: 6 })).toBeNull();
  });

  it('activates the last chapter once scrolled to the bottom', () => {
    expect(resolveActiveChapterKey(chapters, { startIndex: 13, endIndex: 18 })).toBe('message-12');
  });

  describe('when an ask shares a unit with prose', () => {
    const target = { kind: 'persisted' as const, messageId: 'shared', transcriptId: 'test' };
    const shared: Chapter[] = [
      chapter(0),
      { unitIndex: 3, kind: 'prose', followsUnlistedInput: false, target, label: 'prose', sequenceId: 3 },
      { unitIndex: 3, kind: 'ask', state: 'answered', target, label: 'ask', sequenceId: 3 },
      chapter(6),
    ];

    it('activates only the prose while its unit is at the top', () => {
      expect(resolveActiveChapterKey(shared, { startIndex: 3, endIndex: 5 })).toBe('shared');
    });

    it('activates the ask once its unit is above the top', () => {
      expect(resolveActiveChapterKey(shared, { startIndex: 4, endIndex: 5 })).toBe('ask:shared');
    });
  });
});
