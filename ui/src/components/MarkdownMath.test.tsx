import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { describe, expect, it, vi } from 'vitest';
import { MarkdownRenderer } from './MarkdownRenderer';
import { StreamingBlocks } from './StreamingMessage';
import { MarkdownViewerBody } from './viewer/MarkdownViewerBody';

const tex = String.raw`\text{Reachable} \subseteq \text{Acceptable}`;
const display = `$$\n${tex}\n$$`;

function conversation(source: string) {
  return <MemoryRouter><MarkdownRenderer mode="conversation">{source}</MarkdownRenderer></MemoryRouter>;
}

function file(source: string, findQuery?: string) {
  return <MemoryRouter><MarkdownViewerBody
    content={source}
    modifiedLines={new Set()}
    highlightedLine={null}
    registerLineRef={() => {}}
    {...(findQuery ? { findQuery } : {})}
  /></MemoryRouter>;
}

function expectDisplay(container: HTMLElement) {
  const equation = container.querySelector('.markdown-math-display .katex-display');
  expect(equation?.querySelector('math')).toHaveAttribute('display', 'block');
  expect(equation?.querySelector('.katex-html')?.textContent).toBe('Reachable⊆Acceptable');
  expect(equation?.querySelector('annotation')?.textContent).toBe(tex);
  expect(equation?.textContent).not.toContain('$$');
}

describe.each([['conversation', conversation], ['document', file]] as const)('math in %s Markdown', (_name, surface) => {
  it.each([display, `$$${tex}$$`])('typesets a standalone display expression', (source) => {
    const { container } = render(surface(source));
    expectDisplay(container);
  });

  it('typesets inline math without changing prices, escapes, code, or Markdown links', () => {
    const source = 'Solve $x^2$ for [details](https://example.com). $5–$10 or \\$5. `$$x^2$$`\n\n```math\n$x^2$\n```';
    const { container } = render(surface(source));
    expect(container.querySelectorAll('.katex')).toHaveLength(1);
    expect(container.querySelector('.markdown-math-inline math')).toBeInTheDocument();
    expect(container.textContent).toContain('$5–$10 or $5.');
    expect(container.textContent).toContain('$$x^2$$');
    expect(container.querySelector('code.language-math')?.textContent).toContain('$x^2$');
    expect(screen.getByRole('link', { name: 'details' })).toHaveAttribute('href', 'https://example.com');
  });

  it('leaves malformed math readable and never admits HTML or URLs from formulas', () => {
    const unsupported = String.raw`$\notKnown{safe}$`;
    const unsafe = String.raw`$\href{https://example.com}{external}$ $\htmlId{source-id}{x}$ $\includegraphics{https://example.com/remote.png}$`;
    const { container } = render(surface(`${unsupported}\n\n${unsafe}\n\n<img src=x onerror=alert(1)>`));
    expect(container.textContent).toContain(unsupported);
    expect(container.querySelector('a, img, #source-id, [onerror]')).toBeNull();
  });
});

it('typesets math inside a conversation disclosure with normal references', () => {
  const { container } = render(conversation(`<details open><summary>Example $x^2$</summary>\n\n${display}\n\n[documentation][ref]\n\n</details>\n\n[ref]: https://example.com`));
  const details = container.querySelector('details')!;
  expect(details.querySelector('summary .katex')).toBeInTheDocument();
  expectDisplay(details);
  expect(screen.getByRole('link', { name: 'documentation' })).toHaveAttribute('href', 'https://example.com');
});

it('keeps document Find and source-line anchors after math', () => {
  const { container } = render(file('Before $x^2$ and after.', 'after'));
  expect(container.querySelector('p[data-line="1"] .katex')).toBeInTheDocument();
  expect(container.querySelector('mark')?.textContent).toBe('after');
});

it('keeps an unfinished streaming equation readable and typesets it when closed', async () => {
  const streaming = (text: string) => <MemoryRouter><StreamingBlocks text={text} /></MemoryRouter>;
  const { container, rerender } = render(streaming(`$$\n${tex}`));
  await waitFor(() => expect(container.textContent).toContain(`$$\n${tex}`));
  expect(container.querySelector('.katex')).toBeNull();
  rerender(streaming(display));
  await waitFor(() => expectDisplay(container));
});

it.each([conversation, file])('a price does not consume the next formula or a Markdown link', (surface) => {
  const { container } = render(surface('Cost ($5) + ($x$). A $5 fee (see [prices](https://example.com)) and then **$x^2$**.'));
  expect(container.textContent).toContain('Cost ($5) + (');
  expect(container.textContent).toContain('A $5 fee');
  expect(screen.getByRole('link', { name: 'prices' })).toBeVisible();
  expect(container.querySelectorAll('.katex')).toHaveLength(2);
  expect(container.querySelector('strong .katex')).toBeInTheDocument();
});

it.each([conversation, file])('supports escaped dollars inside TeX and prose beside a display equation', (surface) => {
  const inline = String.raw`$\text{Price: \$5}$`;
  const { container } = render(surface(`Before\n${display}\nAfter ${inline}.`));
  expectDisplay(container);
  expect(container.querySelector('.markdown-math-inline .katex-html')?.textContent).toContain('Price: $5');
});

it('preserves the pre-math heading slug and follows the existing hash link during Find', () => {
  const { container } = render(file('# Example $x _1 y_ + z$\n\n[Jump](#example-x-1-y-z)', 'Example'));
  const heading = screen.getByRole('heading');
  expect(heading).toHaveAttribute('id', 'example-x-1-y-z');
  expect(heading.querySelector('.katex')).toBeInTheDocument();
  const scroll = vi.spyOn(heading, 'scrollIntoView');
  fireEvent.click(screen.getByRole('link', { name: 'Jump' }));
  expect(scroll).toHaveBeenCalledWith({ behavior: 'smooth', block: 'start' });
  expect(container.querySelector('h1 mark')).toHaveTextContent('Example');
});

it('marks supported display and inline math without replacing them with TeX', () => {
  const { container, rerender } = render(file(`Before\n${display}\nAfter $${tex}$.`, '⊆'));
  expectDisplay(container);
  const matches = container.querySelectorAll('mark');
  expect(matches).toHaveLength(2);
  expect(matches[0]?.querySelector('.katex-html')?.textContent).toBe('Reachable⊆Acceptable');
  expect(matches[1]?.querySelector('.katex-html')?.textContent).toBe('Reachable⊆Acceptable');
  rerender(file(`Before\n${display}\nAfter $${tex}$.`, 'subseteq'));
  expect(container.querySelector('mark')).toBeNull();
  expectDisplay(container);
});

it('finds ordinary text after math, a hard break, and an inline image inside a tight list', () => {
  const { container } = render(file(`- $${tex}$  \n  ![image](image.png) **target**`, 'target'));
  expect(container.querySelector('li .katex')).toBeInTheDocument();
  expect(container.querySelector('li strong mark')).toHaveTextContent('target');
});

it.each([['$x$', 'x'], ['Energy $E=mc^2$', 'energy-emc2']])('follows the existing anchor for heading %s', (title, id) => {
  render(file(`# ${title}\n\n[Jump](#${id})`));
  const heading = screen.getByRole('heading');
  expect(heading).toHaveAttribute('id', id);
  expect(heading.querySelector('.katex')).toBeInTheDocument();
  const scroll = vi.spyOn(heading, 'scrollIntoView');
  fireEvent.click(screen.getByRole('link', { name: 'Jump' }));
  expect(scroll).toHaveBeenCalledWith({ behavior: 'smooth', block: 'start' });
});

it('does not find text by skipping over a typeset formula', () => {
  const { container } = render(file('red$x$blue', 'redblue'));
  expect(container.querySelector('mark')).toBeNull();
  expect(container.querySelector('.katex')).toBeInTheDocument();
});
