import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MarkdownRenderer } from './MarkdownRenderer';
import { SvgArtifactAccessContext } from '../contexts/SvgArtifactAccessContext';
import { MarkdownViewerBody } from './viewer/MarkdownViewerBody';

const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 80">
  <rect width="160" height="80" fill="#124"/>
  <text x="8" y="22" fill="#fff">Example</text>
</svg>`;
const fetchSvg = vi.fn<typeof fetch>();
const createUrl = vi.fn(() => 'blob:validated-svg');
const revokeUrl = vi.fn();
const makeFile = (content: string) => <MarkdownViewerBody content={content} modifiedLines={new Set()} highlightedLine={null} registerLineRef={() => {}} />;
const makeMessage = (content: string) => <MarkdownRenderer mode="conversation">{content}</MarkdownRenderer>;

beforeEach(() => {
  fetchSvg.mockReset().mockImplementation(async () => new Response(svg, { headers: { 'Content-Type': 'image/svg+xml' } }));
  createUrl.mockClear();
  revokeUrl.mockClear();
  vi.stubGlobal('fetch', fetchSvg);
  vi.stubGlobal('URL', class extends URL {
    static override createObjectURL = createUrl;
    static override revokeObjectURL = revokeUrl;
  });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it('keeps standalone SVG literal when viewing a share link', () => {
  const { container } = render(
    <SvgArtifactAccessContext.Provider value={{ kind: 'share', token: 'share-token' }}>
      {makeMessage(svg)}
    </SvgArtifactAccessContext.Provider>,
  );
  expect(container.textContent).toContain(svg);
  expect(container.querySelector('img, svg')).not.toBeInTheDocument();
  expect(fetchSvg).not.toHaveBeenCalled();
});

describe.each([['message', makeMessage], ['viewer', makeFile]] as const)('static SVG in %s', (_name, surface) => {
  it('renders only server-validated bytes as an image alongside math and links', async () => {
    const { container, unmount } = render(<MemoryRouter>{surface(`${svg}\n\n$x^2$ and [docs](https://example.com/)`)}</MemoryRouter>);
    expect(await screen.findByRole('img', { name: 'SVG illustration' })).toHaveAttribute('src', 'blob:validated-svg');
    expect(fetchSvg).toHaveBeenCalledExactlyOnceWith('/api/markdown/static-svg', expect.objectContaining({ method: 'POST', body: svg }));
    expect(container.querySelector('svg')).not.toBeInTheDocument();
    expect(container.querySelector('.katex')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'docs' })).toHaveAttribute('href', 'https://example.com/');
    unmount();
    expect(revokeUrl).toHaveBeenCalledWith('blob:validated-svg');
  });

  it('keeps fenced examples, incomplete SVG, and ordinary raw HTML literal', () => {
    const source = `\`\`\`svg\n${svg}\n\`\`\`\n\n<b>literal HTML</b>\n\n${svg.slice(0, -6).trimEnd()}`;
    const { container } = render(<MemoryRouter>{surface(source)}</MemoryRouter>);
    expect(container.querySelector('code')?.textContent).toContain(svg);
    expect(container.textContent).toContain('<b>literal HTML</b>');
    expect(container.textContent).toContain(svg.slice(0, -6).trimEnd());
    expect(container.querySelector('b, svg, img')).not.toBeInTheDocument();
    expect(fetchSvg).not.toHaveBeenCalled();
  });

  it('does not promote inline HTML in a tight list to an illustration', () => {
    const inline = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"/>';
    const { container } = render(<MemoryRouter>{surface(`- Compare ${inline} with the original.\n- \`${inline}\``)}</MemoryRouter>);
    expect(container.querySelector('li')?.textContent).toBe(`Compare ${inline} with the original.`);
    expect(container.querySelector('code')?.textContent).toBe(inline);
    expect(screen.queryByRole('img')).not.toBeInTheDocument();
    expect(fetchSvg).not.toHaveBeenCalled();
  });

  it('renders a real HTML block in a list item', async () => {
    const list = `- ${svg.replaceAll('\n', '\n  ')}\n- Another item`;
    render(<MemoryRouter>{surface(list)}</MemoryRouter>);
    expect((await screen.findByRole('img', { name: 'SVG illustration' })).closest('li')).not.toBeNull();
    expect(fetchSvg).toHaveBeenCalledOnce();
  });

  it('passes trailing XML comments with an otherwise complete illustration to the validator', async () => {
    const source = `${svg}\n<!-- Export metadata -->\n<!-- More metadata -->`;
    render(<MemoryRouter>{surface(source)}</MemoryRouter>);
    expect(await screen.findByRole('img', { name: 'SVG illustration' })).toBeVisible();
    expect(fetchSvg).toHaveBeenCalledExactlyOnceWith('/api/markdown/static-svg', expect.objectContaining({ body: source }));
  });

  it('leaves an SVG followed by other text in the same HTML block literal', () => {
    const source = `${svg}\nNot a standalone illustration.`;
    const { container } = render(<MemoryRouter>{surface(source)}</MemoryRouter>);
    expect(container.textContent).toContain(source);
    expect(fetchSvg).not.toHaveBeenCalled();
  });

  it('waits until an illustration is complete in a streamed message', async () => {
    const { container, rerender } = render(<MemoryRouter>{surface(svg.slice(0, -6))}</MemoryRouter>);
    expect(container.textContent).toContain(svg.slice(0, -6).trimEnd());
    expect(fetchSvg).not.toHaveBeenCalled();
    rerender(<MemoryRouter>{surface(svg)}</MemoryRouter>);
    expect(await screen.findByRole('img', { name: 'SVG illustration' })).toBeVisible();
    expect(fetchSvg).toHaveBeenCalledOnce();
  });

  it.each([['<!--', '-->'], ['<![CDATA[', ']]>']])('ignores an apparent closing tag inside unfinished %s', (open, close) => {
    const prefix = `${svg.slice(0, -6)}${open} mentions </svg>`;
    const { container, rerender } = render(<MemoryRouter>{surface(prefix)}</MemoryRouter>);
    expect(container.textContent).toContain(prefix);
    expect(fetchSvg).not.toHaveBeenCalled();
    rerender(<MemoryRouter>{surface(`${prefix}${close}\n</svg>`)}</MemoryRouter>);
    expect(fetchSvg).toHaveBeenCalledOnce();
  });

  it('offers source for rejected SVG without interpreting it as markup', async () => {
    const rejected = svg.replace('</svg>', '  <script>not an illustration</script>\n</svg>');
    fetchSvg.mockImplementationOnce(async () => new Response('Rejected', { status: 400 }));
    const { container } = render(<MemoryRouter>{surface(rejected)}</MemoryRouter>);
    expect(await screen.findByText('SVG illustration unavailable. Show source')).toBeInTheDocument();
    expect(container.querySelector('details pre')?.textContent).toBe(rejected);
    expect(container.querySelector('script, svg, img')).not.toBeInTheDocument();
    expect(createUrl).not.toHaveBeenCalled();
  });

  it('falls back if the browser cannot display the validated image', async () => {
    render(<MemoryRouter>{surface(svg)}</MemoryRouter>);
    fireEvent.error(await screen.findByRole('img', { name: 'SVG illustration' }));
    await waitFor(() => expect(screen.getByText('SVG illustration unavailable. Show source')).toBeInTheDocument());
  });
});
