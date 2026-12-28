import { readFileSync } from 'node:fs';
import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { classifyTableColumn } from './components/conversationMarkdownTableSemantics';
import { CONVERSATION_MARKDOWN_URL_TRANSFORM } from './components/conversationMarkdownImages';
import { MarkdownRenderer } from './components/MarkdownRenderer';
import { parityBlocks, type ParityBlock } from './markdownParity';

interface Vector { name: string; source: string; blocks: ParityBlock[] }

// The native Markdown crate is tested against the same file, so a change to the
// web renderer that is not carried over fails here until the vectors, and then
// the crate, follow.
const vectors = JSON.parse(
  readFileSync('../crates/phoenix-markdown/tests/parity.json', 'utf8'),
) as Vector[];

function shownText(block: ParityBlock): string {
  switch (block.kind) {
    case 'paragraph': case 'heading': return block.content.text;
    case 'code': case 'source': return block.text;
    case 'quote': return block.blocks.map(shownText).join('');
    case 'list': return block.items.flatMap(item => item.blocks.map(shownText)).join('');
    case 'table': return block.rows.flat().map(cell => cell.text).join('');
    case 'rule': return '';
    case 'footnotes': return block.notes.flatMap(note => note.blocks.map(shownText)).join('');
    case 'details': return block.summary.text + block.blocks.map(shownText).join('');
  }
}

function renderedText(source: string): string {
  const { container } = render(
    <MarkdownRenderer mode="conversation" urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}>{source}</MarkdownRenderer>,
  );
  container.querySelectorAll('#footnote-label, [data-footnote-label], [data-footnote-backref]').forEach(node => node.remove());
  container.querySelectorAll('img').forEach(image => image.replaceWith(image.alt || 'Image'));
  return container.textContent ?? '';
}

// Markup decides where line breaks and indentation go.
const withoutSpace = (text: string) => text.replace(/\s/g, '');

describe('native Markdown parity vectors', () => {
  it('has unique names', () => {
    expect(new Set(vectors.map(vector => vector.name)).size).toBe(vectors.length);
  });

  it.each(vectors)('$name is what the web renderer produces', ({ source, blocks }) => {
    expect(parityBlocks(source)).toEqual(blocks);
  });

  // The vectors come from the prepared tree; this is the page itself.
  it.each(vectors)('$name is what MarkdownRenderer shows', ({ source, blocks }) => {
    expect(withoutSpace(renderedText(source))).toBe(withoutSpace(blocks.map(shownText).join('')));
  });
});

const columns = JSON.parse(
  readFileSync('../crates/phoenix-markdown/tests/table_columns.json', 'utf8'),
) as { values: string[]; kind: string }[];

describe('native table column vectors', () => {
  it.each(columns)('$values is $kind', ({ values, kind }) => {
    expect(classifyTableColumn(values)).toBe(kind);
  });
});
