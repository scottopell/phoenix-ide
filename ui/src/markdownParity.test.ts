import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { parityBlocks, type ParityBlock } from './markdownParity';

interface Vector { name: string; source: string; blocks: ParityBlock[] }

// The native Markdown crate is tested against the same file, so a change to the
// web renderer that is not carried over fails here until the vectors, and then
// the crate, follow.
const vectors = JSON.parse(
  readFileSync('../crates/phoenix-markdown/tests/parity.json', 'utf8'),
) as Vector[];

describe('native Markdown parity vectors', () => {
  it('has unique names', () => {
    expect(new Set(vectors.map(vector => vector.name)).size).toBe(vectors.length);
  });

  it.each(vectors)('$name is what the web renderer produces', ({ source, blocks }) => {
    expect(parityBlocks(source)).toEqual(blocks);
  });
});
