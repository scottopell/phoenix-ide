// @vitest-environment node
import fc from 'fast-check';
import { describe, expect, it } from 'vitest';
import type { Nodes, Root } from 'mdast';
import { prepareMarkdownKillable } from './__testutils__/killableMarkdown';

const TEST_TIMEOUT_MS = 60_000;

async function conversation(sources: string[]): Promise<Root[]> {
  const outcome = await prepareMarkdownKillable(sources.map((source) => [source, 'conversation']));
  if (!('results' in outcome)) throw new Error(`Did not complete: ${JSON.stringify(outcome)}`);
  return outcome.results;
}

/** Block types with their literal text, leaving out positions. */
function shape(node: Nodes): unknown {
  if ('children' in node) return [node.type, ...node.children.map(shape)];
  return 'value' in node ? node.value : node.type;
}

describe('killable Markdown harness', () => {
  it('reports the call that never returns', async () => {
    expect(await prepareMarkdownKillable([['a', 'standard'], ['b', 'spin']], 200)).toEqual({ hung: ['b', 'spin'] });
  }, TEST_TIMEOUT_MS);
});

describe('rejected disclosure tags that contain a line ending', () => {
  const paragraph = (text: string) => ['root', ['paragraph', text]];
  const cases: [source: string, expected: unknown][] = [
    ['<details\nn', paragraph('<details\nn')],
    ['<details\nopen>', paragraph('<details\nopen>')],
    ['x <summary\ny', paragraph('x <summary\ny')],
    ['</details\nn', paragraph('</details\nn')],
    ['</summary\nn', paragraph('</summary\nn')],
    ['<details\r\nn', paragraph('<details\r\nn')],
    ['<details\rn', paragraph('<details\rn')],
    ['a <details\nb\nc\nd', paragraph('a <details\nb\nc\nd')],
    ['<details\nopen>tail\nnext', paragraph('<details\nopen>tail\nnext')],
    // Spaces around a line ending inside the tag stay literal, with no break.
    ['<details  \n  open>tail\nnext', paragraph('<details  \n  open>tail\nnext')],
    ['<details\n  a="\n\tb">x', paragraph('<details\n  a="\n\tb">x')],
    ['<details\nopen>z\n\nq', ['root', ['paragraph', '<details\nopen>z'], ['paragraph', 'q']]],
    ['<details\nn\n===', ['root', ['heading', '<details\nn']]],
    ['<details><summary>T</summary><summary\nx>b</details>', paragraph('<details><summary>T</summary><summary\nx>b</details>')],
  ];

  it.each(cases)('returns, as literal text: %j', async (source, expected) => {
    const [tree] = await conversation([source]);
    expect(shape(tree!)).toEqual(expected);
    const last = tree!.children.at(-1)!;
    expect(last.position!.end.offset).toBe(source.length);
  }, TEST_TIMEOUT_MS);

  it('accepts a disclosure whose valid tags contain line endings', async () => {
    const [tree] = await conversation(['<details\nopen>\n<summary\nid=x>T</summary>b</details>']);
    expect(shape(tree!)).toEqual(['root', ['disclosureDetails', ['disclosureSummary', 'T'], ['paragraph', 'b']]]);
  }, TEST_TIMEOUT_MS);
});

describe('prepareMarkdown termination', () => {
  const fragment = fc.constantFrom(
    '<details', '</details', '<summary', '</summary', '<details>', '</details>', '<summary>T</summary>',
    'open', 'n', '=', '"', "'", '>', ' ', '  ', '\t', '\n', '\r', '\r\n', '\n\n',
    '> ', '- ', '1. ', '    ', '| a |', '| - |', '[^a]', '[^a]: ', '[', '](', '[x]: /u', '`', '```', '**', '~~', '---', '﻿',
  );
  const tag = fc.constantFrom('<details', '</details', '<summary', '</summary');
  const container = fc.constantFrom('', 'x ', '> ', '- ', '| ', '[^a]: ', '﻿');
  const source = fc.tuple(container, tag, fc.array(fragment, { minLength: 1, maxLength: 10 }))
    .map(([before, opening, rest]) => before + opening + rest.join(''));

  it.each(['conversation', 'standard'] as const)('returns for every prefix of disclosure-like text in %s mode', async (mode) => {
    const inputs = fc.sample(source, 200).flatMap((text) =>
      Array.from({ length: text.length }, (_, end) => text.slice(0, end + 1)));
    const outcome = await prepareMarkdownKillable(inputs.map((input) => [input, mode]));
    expect('results' in outcome ? 'returned' : outcome).toBe('returned');
  }, TEST_TIMEOUT_MS);
});
