import { describe, expect, it } from 'vitest';
import { CHAPTER_SOURCE_MAX_CHARS, literalDisplayText, proseDisplayText } from './chapterDisplayText';

describe('proseDisplayText', () => {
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
    ['<details><summary>Full log</summary>\n\nline one\n\n</details>', 'Full log'],
    ['Before\n\n<details open>\n<summary>The **log**</summary>\n\nline one\n\n</details>\n\nAfter', 'Before The log line one After'],
    [`<details><summary>Long log</summary>\n\n${'line\n\n'.repeat(900)}</details>\n\nAfter`, 'Long log After'],
  ])('%j displays as %j', (source, expected) => {
    expect(proseDisplayText(source)).toBe(expected);
  });

  it('bounds work on a long source without splitting a surrogate pair', () => {
    const text = proseDisplayText(`${'x'.repeat(CHAPTER_SOURCE_MAX_CHARS - 1)}😀${'y'.repeat(50_000)}`);
    expect(text).toBe('x'.repeat(CHAPTER_SOURCE_MAX_CHARS - 1));
  });
});

const LITERAL_PROMPTS = [
  'edit `__init__.py` and `__main__.py`', 'edit __init__.py and __main__.py', 'src/**/*.ts', '2*3*4', 'C:\\_foo\\*bar',
  '&amp;', '[foo]: http://bar', '1) first', '### not a heading', '- item', '<details><summary>x</summary></details>', '~~no~~ | a | b |',
];

describe('literalDisplayText', () => {
  it.each(LITERAL_PROMPTS)('keeps %j as typed', (text) => {
    expect(literalDisplayText(text)).toBe(text);
  });

  it('collapses whitespace and bounds length without splitting a surrogate pair', () => {
    expect(literalDisplayText('  a\n\n  b ')).toBe('a b');
    expect(literalDisplayText(`${'x'.repeat(CHAPTER_SOURCE_MAX_CHARS - 1)}😀y`)).toBe('x'.repeat(CHAPTER_SOURCE_MAX_CHARS - 1));
  });
});
