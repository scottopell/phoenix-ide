import { readFileSync } from 'node:fs';
import { fromMarkdown } from 'mdast-util-from-markdown';
import { fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter, useLocation } from 'react-router-dom';
import { MarkdownRenderer } from './MarkdownRenderer';
import { prepareMarkdown } from './prepareMarkdown';
import { prepareStreamingBlocks } from './prepareStreamingBlocks';
import { CONVERSATION_MARKDOWN_URL_TRANSFORM, createConversationMarkdownComponents } from './conversationMarkdownImages';
import { describe, expect, it, vi } from 'vitest';
import { ConversationMarkdownAnchor } from './conversationMarkdown';

function CurrentLocation() {
  const location = useLocation();
  return (
    <>
      <output data-testid="location">{`${location.pathname}${location.search}${location.hash}`}</output>
      <output data-testid="location-state">{JSON.stringify(location.state)}</output>
    </>
  );
}

function renderAnchor(href: string, onFileClick?: (path: string) => void) {
  return render(
    <MemoryRouter initialEntries={['/global/coordinator']}>
      <ConversationMarkdownAnchor href={href} onFileClick={onFileClick}>Citation</ConversationMarkdownAnchor>
      <CurrentLocation />
    </MemoryRouter>,
  );
}

describe('ConversationMarkdownAnchor', () => {
  it.each(['@conv:javascript:alert(1)', '@conv:../private', '@conv:58cff20d-81c3-4655-b9d8-61fe615bda28/extra', 'javascript:alert(1)'])('does not promote unsafe or malformed typed href %s', (href) => {
    render(<MemoryRouter><MarkdownRenderer mode="conversation" components={createConversationMarkdownComponents()} urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}>{`[unsafe](${href})`}</MarkdownRenderer></MemoryRouter>);
    expect(document.querySelector('a[href^="/c/"]')).toBeNull();
  });

  it('routes the actual typed conversation citation through the Markdown sanitizer and router', () => {
    render(<MemoryRouter initialEntries={['/global/coordinator']}>
      <MarkdownRenderer mode="conversation" components={createConversationMarkdownComponents()} urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}>
        {'[UI testing conversation](@conv:58cff20d-81c3-4655-b9d8-61fe615bda28)'}
      </MarkdownRenderer>
      <CurrentLocation />
    </MemoryRouter>);
    const link = screen.getByRole('link', { name: 'UI testing conversation' });
    expect(link).toHaveAttribute('href', '/c/58cff20d-81c3-4655-b9d8-61fe615bda28');
    expect(link).not.toHaveAttribute('target');
    fireEvent.click(link);
    expect(screen.getByTestId('location')).toHaveTextContent('/c/58cff20d-81c3-4655-b9d8-61fe615bda28');
    expect(screen.getByTestId('location-state')).toHaveTextContent('/global/coordinator');
  });

  it.each(['', '#message-ee6445ef-fc3e-451b-989a-1fa18225aaa2'])('routes the literal transcript citation with exact pinning and return state (%s)', (fragment) => {
    const transcript = 'aceb02b4-0735-491e-bd5c-854e844f1591';
    const origin = '/global/coordinator?viewer=inspect#message-origin';
    const destination = `/transcript?source_transcript=${transcript}${fragment}`;
    render(<MemoryRouter initialEntries={[origin]}>
      <MarkdownRenderer mode="conversation" components={createConversationMarkdownComponents()} urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}>
        {`[Proposal](@transcript:aceb02b4-0735-491e-bd5c-854e844f1591${fragment})`}
      </MarkdownRenderer>
      <CurrentLocation />
    </MemoryRouter>);
    const link = screen.getByRole('link', { name: 'Proposal' });
    expect(link).toHaveAttribute('href', destination);
    expect(link).not.toHaveAttribute('target');
    fireEvent.click(link);
    expect(screen.getByTestId('location').textContent).toBe(destination);
    expect(screen.getByTestId('location-state').textContent).toBe(JSON.stringify({
      conversationReturnOrigin: { kind: 'coordinator', href: origin },
    }));
  });

  it.each([
    '@transcript:',
    '@transcript:row#message-',
    '@transcript:row#other',
    '@transcript:row#message-id#extra',
    '@transcript:aceb02b4-0735-491e-bd5c-854e844f1591#message-ee6445ef-fc3e-451b-989a-1fa18225aaa2#extra',
    'javascript:alert(1)',
    'data:text/html,unsafe',
    'file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md',
    'phoenix://conversation/58cff20d-81c3-4655-b9d8-61fe615bda28',
  ])('renders unsafe or malformed href as non-navigable unsupported text: %s', (href) => {
    render(<MemoryRouter><MarkdownRenderer mode="conversation" components={createConversationMarkdownComponents()} urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}>{`[unsafe](${href})`}</MarkdownRenderer></MemoryRouter>);
    expect(screen.queryByRole('link', { name: 'unsafe' })).not.toBeInTheDocument();
    const unsupported = screen.getByText('unsafe');
    expect(unsupported.tagName).toBe('SPAN');
    expect(unsupported).toHaveAttribute('data-unsupported-link', 'true');
  });

  it.each([
    '@transcript:aceb02b4-0735-491e-bd5c-854e844f1591',
    '@transcript:aceb02b4-0735-491e-bd5c-854e844f1591#message-ee6445ef-fc3e-451b-989a-1fa18225aaa2',
  ])('does not promote transcript references used as image sources: %s', (src) => {
    render(<MemoryRouter><MarkdownRenderer mode="conversation" components={createConversationMarkdownComponents()} urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}>{`![Proposal](${src})`}</MarkdownRenderer></MemoryRouter>);
    expect(screen.queryByRole('img', { name: 'Proposal' })).not.toBeInTheDocument();
    expect(screen.getByText('Image unavailable: Proposal.')).toBeVisible();
  });

  it.each([
    'café', 'caf%C3%A9', '%', '%25', 'has[bracket]', 'has%5Bbracket%5D',
    'old%2Frow', 'old%2frow', 'history/row?x=1&source_transcript=other',
    '.', '..', '../private', 'javascript:alert(1)', "punct!$'()*+,;=:@[]/?",
  ])('promotes original opaque MDAST URLs losslessly through every tree path: %s', id => {
    const inline = `[exact](<@transcript:${id}#message-${id}>) [whole](<@transcript:${id}>)`;
    const reference = `[exact][e] [whole][w] ![not a link][e]\n\n[e]: <@transcript:${id}#message-${id}>\n[w]: <@transcript:${id}>`;
    const prepared = prepareMarkdown(reference, 'conversation');
    const stream = prepareStreamingBlocks(`before\n\n\`\`\`text\ncode\n\`\`\`\n\n${reference}`).filter(block => block.type === 'markdown').at(-1)!;
    const trees = [
      { source: inline }, { source: reference }, { source: reference, tree: prepared },
      { source: stream.content, tree: stream.tree },
      // A caller-supplied parser tree can retain unresolved reference nodes.
      { source: reference, tree: fromMarkdown(reference) },
    ];
    const original = JSON.stringify(prepared);
    for (const { source, tree } of trees) {
      const view = render(<MemoryRouter initialEntries={['/global?viewer=inspect']}>
        <MarkdownRenderer mode="conversation" tree={tree} components={createConversationMarkdownComponents()} urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}>{source}</MarkdownRenderer>
        <CurrentLocation />
      </MemoryRouter>);
      for (const name of ['exact', 'whole']) {
        const link = screen.getByRole('link', { name });
        const expected = `/transcript?source_transcript=${encodeURIComponent(id)}${name === 'exact' ? `#message-${encodeURIComponent(id)}` : ''}`;
        const expectedUrl = new URL(expected, 'https://phoenix.test');
        expect(link).toHaveAttribute('href', `${expectedUrl.pathname}${expectedUrl.search}${expectedUrl.hash}`);
        const url = new URL(link.getAttribute('href')!, 'https://phoenix.test');
        expect(url.pathname).toBe('/transcript');
        expect(url.searchParams.getAll('source_transcript')).toEqual([id]);
        if (name === 'exact') expect(decodeURIComponent(url.hash.slice('#message-'.length))).toBe(id);
      }
      if (source !== inline) {
        expect(screen.queryByRole('img', { name: 'not a link' })).not.toBeInTheDocument();
        expect(screen.getByText('Image unavailable: not a link.')).toBeVisible();
      }
      fireEvent.click(screen.getByRole('link', { name: 'exact' }));
      expect(JSON.parse(screen.getByTestId('location-state').textContent!)).toEqual({
        conversationReturnOrigin: { kind: 'coordinator', href: '/global?viewer=inspect' },
      });
      view.unmount();
    }
    expect(JSON.stringify(prepared)).toBe(original);
  });

  it('resolves full, collapsed, and shortcut reference links without promoting shared image definitions', () => {
    const source = '[full][ref] [ref][] [ref] ![image][ref]\n\n[ref]: <@transcript:literal%20row#message-m%2Fid> "title"\n[ref]: <@transcript:other>';
    render(<MemoryRouter><MarkdownRenderer mode="conversation" tree={fromMarkdown(source)} components={createConversationMarkdownComponents()} urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM} /></MemoryRouter>);
    for (const link of screen.getAllByRole('link')) {
      expect(link).toHaveAttribute('href', '/transcript?source_transcript=literal%2520row#message-m%252Fid');
      expect(link).toHaveAttribute('title', 'title');
    }
    expect(screen.getAllByRole('link')).toHaveLength(3);
    expect(screen.queryByRole('img', { name: 'image' })).not.toBeInTheDocument();
    expect(screen.getByText('Image unavailable: image.')).toBeVisible();
  });

  it('does not add typed promotion to standard Markdown or change default unsafe-scheme filtering', () => {
    const view = render(<MarkdownRenderer mode="standard">{'[typed](<@transcript:café>) [bad](javascript:alert%281%29) [web](https://example.com)'}</MarkdownRenderer>);
    expect(screen.getByText('typed', { selector: 'a' })).toHaveAttribute('href', '');
    expect(screen.getByText('bad', { selector: 'a' })).toHaveAttribute('href', '');
    expect(screen.getByRole('link', { name: 'web' })).toHaveAttribute('href', 'https://example.com');
    view.unmount();
    render(<MemoryRouter><MarkdownRenderer mode="conversation">{'[typed](<@transcript:literal%20row>) [bad](javascript:alert%281%29)'}</MarkdownRenderer></MemoryRouter>);
    expect(screen.getByRole('link', { name: 'typed' })).toHaveAttribute('href', '/transcript?source_transcript=literal%2520row');
    expect(screen.getByText('bad', { selector: 'a' })).toHaveAttribute('href', '');
  });

  it.each(['row space', 'row\tspace', 'row#extra', 'row#message-', 'row#message-bad#extra'])('does not promote malformed parsed typed URLs: %s', id => {
    render(<MemoryRouter><MarkdownRenderer mode="conversation" components={createConversationMarkdownComponents()} tree={{
      type: 'root', children: [{ type: 'paragraph', children: [{ type: 'link', url: `@transcript:${id}`, children: [{ type: 'text', value: 'bad' }] }] }],
    }} /></MemoryRouter>);
    expect(screen.queryByRole('link', { name: 'bad' })).not.toBeInTheDocument();
    expect(screen.getByText('bad')).toHaveAttribute('data-unsupported-link', 'true');
  });

  it.each(['/c/source#message-id', 'https://example.com/source'])('adds inline affordance without replacing caller props for %s', (href) => {
    const onClick = vi.fn((event: React.MouseEvent<HTMLAnchorElement>) => event.preventDefault());
    render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <ConversationMarkdownAnchor href={href} className="citation" title="Source" onClick={onClick}>
          Citation
        </ConversationMarkdownAnchor>
        <a href="https://example.com/other" className="button">Unrelated action</a>
        <CurrentLocation />
      </MemoryRouter>,
    );

    const link = screen.getByRole('link', { name: 'Citation' });
    expect(link).toHaveClass('citation', 'conversation-markdown-link');
    expect(link).toHaveAttribute('href', href);
    expect(link).toHaveAttribute('title', 'Source');
    expect(screen.getByRole('link', { name: 'Unrelated action' })).not.toHaveClass('conversation-markdown-link');
    fireEvent.click(link);
    expect(onClick).toHaveBeenCalledOnce();
    expect(screen.getByTestId('location')).toHaveTextContent('/global/coordinator');
  });

  it('preserves native modified-click behavior for in-app links', () => {
    renderAnchor('/c/source#message-id');

    fireEvent.click(screen.getByRole('link', { name: 'Citation' }), { ctrlKey: true });
    expect(screen.getByTestId('location')).toHaveTextContent('/global/coordinator');
  });

  it.each([
    '/c/source',
    '/product-conversations/source',
    '/product-conversations/source?viewer=inspect',
    '/product-conversations/source#message-id',
    '/product-conversations/source?source_transcript=old#message-id',
    '/product-conversations/source/',
    '/chains/root',
    '/chains/root?viewer=inspect#message-id',
    '/global',
    '/global?viewer=inspect#message-id',
    '/global/source',
    '/global/source?viewer=inspect#message-id',
  ])('routes supported path %s before local file detection, including same-origin absolute URLs', (path) => {
    for (const href of [path, `${window.location.origin}${path}`]) {
      const onFileClick = vi.fn();
      const view = renderAnchor(href, onFileClick);
      const link = screen.getByRole('link', { name: 'Citation' });
      const destination = path.replace(/\/$/, '');
      expect(link).toHaveAttribute('href', destination);
      expect(link).not.toHaveAttribute('target');
      fireEvent.click(link);
      expect(screen.getByTestId('location').textContent).toBe(destination);
      expect(onFileClick).not.toHaveBeenCalled();
      expect(screen.getByTestId('location-state').textContent).toBe(
        /^\/(?:c|product-conversations)\//.test(path)
          ? JSON.stringify({ conversationReturnOrigin: { kind: 'coordinator', href: '/global/coordinator' } })
          : 'null',
      );
      view.unmount();
    }
  });

  it.each([
    'https://example.com/product-conversations/source?viewer=inspect#message-id',
    '//example.com/product-conversations/source',
    `//${window.location.host}/product-conversations/source`,
    'mailto:user@example.com',
  ])('preserves external browser-link behavior for safe non-app destination %s', (href) => {
    renderAnchor(href);
    const link = screen.getByRole('link', { name: 'Citation' });
    expect(link).toHaveAttribute('href', href);
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
  });

  it('navigates same-conversation #message- anchors in-app without target="_blank"', () => {
    renderAnchor('#message-id');
    const link = screen.getByRole('link', { name: 'Citation' });
    expect(link).toHaveAttribute('href', '/global/coordinator#message-id');
    expect(link).not.toHaveAttribute('target');
    fireEvent.click(link);
    expect(screen.getByTestId('location').textContent).toBe('/global/coordinator#message-id');
  });

  it.each([
    'product-conversations/source',
    './product-conversations/source',
    '../c/source',
    '?viewer=inspect',
    '/c',
    '/chains',
    '#unknown-heading',
    '/api/files/read',
    '/preview/tmp/example.png',
    'file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md',
  ])('renders unrecognized or unsupported destination as non-navigable text: %s', (href) => {
    renderAnchor(href);
    expect(screen.queryByRole('link', { name: 'Citation' })).not.toBeInTheDocument();
    const unsupported = screen.getByText('Citation');
    expect(unsupported).toHaveAttribute('data-unsupported-link', 'true');
  });

  it.each([
    '/conversation/source',
    '/product-conversation/source',
    '/product-conversations/source/nested',
    '/c/source/nested',
    '/chains/root/nested',
    '/global/source/nested',
    '/c/src/main.rs',
    './src/main.rs',
    'src/main.rs',
  ])('keeps file candidates and unsupported route shapes in the file viewer: %s', (path) => {
    const onFileClick = vi.fn();
    renderAnchor(path, onFileClick);
    expect(screen.queryByRole('link', { name: 'Citation' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Citation' }));
    expect(onFileClick).toHaveBeenCalledWith(path);
    expect(screen.getByTestId('location').textContent).toBe('/global/coordinator');
  });

  it.each([
    { ctrlKey: true },
    { metaKey: true },
    { shiftKey: true },
    { altKey: true },
    { button: 1 },
  ])('leaves modified or non-primary alias clicks to the browser: %j', (clickOptions) => {
    const onFileClick = vi.fn();
    renderAnchor('/product-conversations/source?viewer=inspect#message-id', onFileClick);
    const link = screen.getByRole('link', { name: 'Citation' });
    const browserDefaultAllowed = fireEvent.click(link, clickOptions);
    expect(browserDefaultAllowed).toBe(true);
    expect(screen.getByTestId('location').textContent).toBe('/global/coordinator');
    expect(onFileClick).not.toHaveBeenCalled();
  });

  it.each(['/c/source', '/product-conversations/source', '/chains/root', '/global', '/global/source'])(
    'emits a directly loadable slashless href for modified clicks and copying %s/', (path) => {
      const destination = `${path}?viewer=inspect&reference=old%3Amember#message-old%3Amsg`;
      for (const href of [`${path}/?viewer=inspect&reference=old%3Amember#message-old%3Amsg`, `${window.location.origin}${path}/?viewer=inspect&reference=old%3Amember#message-old%3Amsg`]) {
        const onFileClick = vi.fn();
        const view = renderAnchor(href, onFileClick);
        const link = screen.getByRole<HTMLAnchorElement>('link', { name: 'Citation' });
        expect(link).toHaveAttribute('href', destination);
        expect(link.href).toBe(`${window.location.origin}${destination}`);
        for (const clickOptions of [{ ctrlKey: true }, { metaKey: true }, { shiftKey: true }, { altKey: true }, { button: 1 }]) {
          expect(fireEvent.click(link, clickOptions)).toBe(true);
          expect(screen.getByTestId('location').textContent).toBe('/global/coordinator');
        }
        expect(onFileClick).not.toHaveBeenCalled();
        view.unmount();
      }
    },
  );

  it('supports keyboard-style activation through a native anchor without a file action', () => {
    const onFileClick = vi.fn();
    renderAnchor('/product-conversations/source?viewer=inspect#message-id', onFileClick);
    const link = screen.getByRole('link', { name: 'Citation' });
    link.focus();
    expect(link).toHaveFocus();
    // Native keyboard activation dispatches a primary click with detail 0.
    fireEvent.click(link, { detail: 0 });
    expect(screen.getByTestId('location').textContent).toBe('/product-conversations/source?viewer=inspect#message-id');
    expect(onFileClick).not.toHaveBeenCalled();
  });

  it('preserves the complete Coordinator origin for alias navigation', () => {
    render(
      <MemoryRouter initialEntries={['/global/coordinator?viewer=inspect#message-origin']}>
        <ConversationMarkdownAnchor href="/product-conversations/source">Citation</ConversationMarkdownAnchor>
        <CurrentLocation />
      </MemoryRouter>,
    );
    fireEvent.click(screen.getByRole('link', { name: 'Citation' }));
    expect(screen.getByTestId('location-state').textContent).toBe(
      JSON.stringify({ conversationReturnOrigin: { kind: 'coordinator', href: '/global/coordinator?viewer=inspect#message-origin' } }),
    );
  });

  it('keeps code literal and unsafe schemes sanitized through the existing Markdown renderer', () => {
    const onFileClick = vi.fn();
    const { container } = render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <MarkdownRenderer mode="conversation"
          components={createConversationMarkdownComponents({ onFileClick })}
          urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
        >
          {'[Citation](/product-conversations/source)\n\n`/product-conversations/source`\n\n```text\n[Citation](/product-conversations/source)\n```\n\n[unsafe](javascript:alert%281%29)'}
        </MarkdownRenderer>
        <CurrentLocation />
      </MemoryRouter>,
    );
    expect(screen.getAllByRole('link', { name: 'Citation' })).toHaveLength(1);
    expect(container.querySelectorAll('code')).toHaveLength(2);
    expect(container.querySelector('pre code')?.textContent).toContain('[Citation](/product-conversations/source)');
    expect(screen.getByText('unsafe').closest('a')).toBeNull();
    expect(screen.getByText('unsafe')).toHaveAttribute('data-unsupported-link', 'true');
    fireEvent.click(screen.getByRole('link', { name: 'Citation' }));
    expect(screen.getByTestId('location').textContent).toBe('/product-conversations/source');
    expect(onFileClick).not.toHaveBeenCalled();
  });

  it('navigates app-relative conversation message citations in the current Phoenix context', () => {
    renderAnchor('/c/source-conversation#message-message-id');

    const link = screen.getByRole('link', { name: 'Citation' });
    expect(link).not.toHaveAttribute('target');
    fireEvent.click(link);
    expect(screen.getByTestId('location')).toHaveTextContent('/c/source-conversation#message-message-id');
    expect(screen.getByTestId('location-state')).toHaveTextContent(
      JSON.stringify({ conversationReturnOrigin: { kind: 'coordinator', href: '/global/coordinator' } }),
    );
  });

  it('treats same-origin absolute URLs as in-app destinations', () => {
    renderAnchor(`${window.location.origin}/c/source?view=chat#message-message-id`);

    const link = screen.getByRole('link', { name: 'Citation' });
    expect(link).not.toHaveAttribute('target');
    fireEvent.click(link);
    expect(screen.getByTestId('location')).toHaveTextContent('/c/source?view=chat#message-message-id');
  });

  it.each(['/c/source', '/product-conversations/source'])('does not attach a Coordinator return origin outside Global for %s', (href) => {
    render(
      <MemoryRouter initialEntries={['/c/current']}>
        <ConversationMarkdownAnchor href={href}>Citation</ConversationMarkdownAnchor>
        <CurrentLocation />
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByRole('link', { name: 'Citation' }));
    expect(screen.getByTestId('location-state')).toHaveTextContent('null');
  });

  it('opens external destinations in a separate safe browsing context', () => {
    renderAnchor('https://example.com/source');

    expect(screen.getByRole('link', { name: 'Citation' })).toHaveAttribute('target', '_blank');
    expect(screen.getByRole('link', { name: 'Citation' })).toHaveAttribute('rel', 'noopener noreferrer');
  });

  it('preserves local file-path viewer behavior', () => {
    const onFileClick = vi.fn();
    renderAnchor('/work/phoenix/src/main.rs', onFileClick);

    expect(screen.queryByRole('link', { name: 'Citation' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Citation' })).not.toHaveClass('conversation-markdown-link');
    fireEvent.click(screen.getByRole('button', { name: 'Citation' }));
    expect(onFileClick).toHaveBeenCalledWith('/work/phoenix/src/main.rs');
  });
});

describe('ConversationMarkdownAnchor CSS affordance', () => {
  const css = readFileSync('src/components/conversationMarkdown.css', 'utf8');
  const inlineSelector = "a.conversation-markdown-link[href]:not([role='button'])";

  it('underlines inline links without hover, including on touch, with theme-aware color', () => {
    const baseRule = css.slice(css.indexOf(`${inlineSelector} {`), css.indexOf('}'));
    expect(baseRule).toContain('color: color-mix(in srgb, var(--accent-blue) 90%, var(--text-primary))');
    expect(baseRule).toContain('text-decoration-line: underline');
    expect(baseRule).toContain('text-decoration-thickness: 1px');
    expect(baseRule).toContain('text-underline-offset: 0.15em');
    expect(css).not.toContain('@media');
  });

  it.each(['dark', 'light'])('has at least 4.5:1 text contrast on %s conversation surfaces', (theme) => {
    const appCss = readFileSync('src/index.css', 'utf8');
    const themeRule = appCss.match(new RegExp(`\\[data-theme="${theme}"\\]\\s*\\{([^}]+)`))?.[1] ?? '';
    const rgb = (token: string) => {
      const hex = themeRule.match(new RegExp(`${token}:\\s*#([a-f0-9]+)`, 'i'))?.[1] ?? '';
      expect(hex.length).toBeGreaterThan(0);
      const expanded = hex.length === 3 ? [...hex].map((digit) => digit + digit).join('') : hex;
      return [0, 2, 4].map((offset) => parseInt(expanded.slice(offset, offset + 2), 16) / 255);
    };
    const luminance = (color: number[]) => color.reduce((sum, channel, index) => {
      const linear = channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
      return sum + linear * ([0.2126, 0.7152, 0.0722][index] ?? 0);
    }, 0);
    const blue = rgb('--accent-blue');
    const text = rgb('--text-primary');
    const linkLuminance = luminance(blue.map((channel, index) => channel * 0.9 + (text[index] ?? 0) * 0.1));
    for (const surface of ['--bg-primary', '--bg-secondary', '--bg-tertiary']) {
      const backgroundLuminance = luminance(rgb(surface));
      const contrast = (Math.max(linkLuminance, backgroundLuminance) + 0.05)
        / (Math.min(linkLuminance, backgroundLuminance) + 0.05);
      expect(contrast).toBeGreaterThanOrEqual(4.5);
    }
  });

  it('keeps all rules scoped to inline links or unsupported-link spans and excludes button semantics', () => {
    const selectors = [...css.matchAll(/([^{}]+)\{[^{}]*\}/g)].flatMap((match) => (match[1] ?? '').trim().split(/,\s*/));
    expect(selectors.length).toBeGreaterThan(0);
    for (const selector of selectors) {
      expect(selector).toMatch(/^(?:a\.conversation-markdown-link\[href\]:not\(\[role='button'\]\)|span\.conversation-markdown-unsupported-link)/);
    }
  });

  it('provides a visible keyboard focus outline independent of hover', () => {
    const focusRule = css.slice(css.indexOf(`${inlineSelector}:focus-visible {`));
    expect(focusRule).toContain('outline: 2px solid currentcolor');
    expect(focusRule).toContain('outline-offset: 3px');
  });
});
