import { render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { describe, expect, it } from 'vitest';
import { MarkdownRenderer } from './MarkdownRenderer';
import { StreamingBlocks } from './StreamingMessage';
import { MarkdownViewerBody } from './viewer/MarkdownViewerBody';

function conversation(source: string) {
  return <MemoryRouter><MarkdownRenderer mode="conversation">{source}</MarkdownRenderer></MemoryRouter>;
}

function fileViewer(source: string) {
  return <MemoryRouter><MarkdownViewerBody
    content={source}
    modifiedLines={new Set()}
    highlightedLine={null}
    registerLineRef={() => {}}
  /></MemoryRouter>;
}

function formulas(container: HTMLElement) {
  return Array.from(container.querySelectorAll('.katex annotation'), (annotation) => annotation.textContent);
}

describe.each([['conversation', conversation], ['document', fileViewer]] as const)('math delimiters in %s Markdown', (_name, surface) => {
  it('keeps dollars in Markdown link labels and destinations', () => {
    const shortcut = render(surface('[Label $x]—$y$.\n\n[label $x]: https://example.net'));
    expect(screen.getByRole('link', { name: 'Label $x' })).toHaveAttribute('href', 'https://example.net');
    expect(formulas(shortcut.container)).toEqual(['y']);
    shortcut.unmount();

    const { container } = render(surface('[Label $x](https://example.com/$path) and [math $[a,b]$](https://example.com) and [$(0,1]$](https://example.org).'));
    expect(screen.getByRole('link', { name: 'Label $x' })).toHaveAttribute('href', 'https://example.com/$path');
    expect(container.querySelector('a[href="https://example.org"] .katex')).toBeInTheDocument();
    expect(formulas(container)).toEqual(['[a,b]', '(0,1]']);
  });

  it('does not consume Markdown code between double dollars', () => {
    const { container } = render(surface('See $$x `inline` y$$.'));
    expect(container.querySelector('code')?.textContent).toBe('inline');
    expect(container.textContent).toBe('See $$x inline y$$.');
    expect(formulas(container)).toEqual([]);
  });

  it('keeps a price literal before signed math and supports numeric arithmetic', () => {
    const { container } = render(surface('Price ($5) plus ($-x$), then $2 + 2$, $2(3+4)$, and $2 xy+1$.'));
    expect(container.textContent).toContain('Price ($5) plus (');
    expect(formulas(container)).toEqual(['-x', '2 + 2', '2(3+4)', '2 xy+1']);
  });
});

it('does not pair a price with the opening dollar of an unfinished streamed formula', async () => {
  const streaming = (text: string) => <MemoryRouter><StreamingBlocks text={text} /></MemoryRouter>;
  const { container, rerender } = render(streaming('Price ($5) plus ($'));
  await waitFor(() => expect(container.textContent).toBe('Price ($5) plus ($'));
  expect(formulas(container)).toEqual([]);
  rerender(streaming('Price ($5) plus ($-x$)'));
  await waitFor(() => expect(formulas(container)).toEqual(['-x']));
  expect(container.textContent).toContain('Price ($5) plus (');
});

it.each(['$$x$$', '$$\nx\n$$', '$$x$$  '])(
  'keeps a streamed display centered after prose arrives on the next line: %j', async (display) => {
    const streaming = (text: string) => <MemoryRouter><StreamingBlocks text={text} /></MemoryRouter>;
    const { container, rerender } = render(streaming(display));
    await waitFor(() => expect(container.querySelector('.markdown-math-display math')).toHaveAttribute('display', 'block'));
    rerender(streaming(`${display}\nFollowing prose.`));
    await waitFor(() => expect(container.textContent).toContain('Following prose.'));
    expect(container.querySelector('.markdown-math-display math')).toHaveAttribute('display', 'block');
  },
);
