import { describe, expect, it } from 'vitest';
import { CHAPTER_SOURCE_MAX_CHARS, chapterDisplayText } from './chapterDisplayText';

describe('chapterDisplayText', () => {
  it.each([
    ['### Verifying interrupted tools', 'Verifying interrupted tools'],
    ['## Result\n\nThe **fix** is _done_ in `main.rs`.', 'Result The fix is done in main.rs.'],
    ['See [the log](https://example.com/a/b) and ![shot](x.png)', 'See the log and shot'],
    ['- first\n- second', 'first second'],
    ['6. Write the test', '6. Write the test'],
    ['1. one\n2. two', '1. one 2. two'],
    ['> quoted\n> text', 'quoted text'],
    ['```sh\nmake test\n```', 'make test'],
    ['| a | b |\n| - | - |\n| c | d |', 'a b c d'],
    ['rename snake_case_name, a*b and x < y', 'rename snake_case_name, a*b and x < y'],
    ['Use <Widget> here', 'Use <Widget> here'],
    ['  spaced\n out  ', 'spaced out'],
    ['---', '---'],
  ])('%j displays as %j', (source, expected) => {
    expect(chapterDisplayText(source)).toBe(expected);
  });

  it('bounds work on a long source without splitting a surrogate pair', () => {
    const text = chapterDisplayText(`${'x'.repeat(CHAPTER_SOURCE_MAX_CHARS - 1)}😀${'y'.repeat(50_000)}`);
    expect(text).toBe('x'.repeat(CHAPTER_SOURCE_MAX_CHARS - 1));
  });
});
