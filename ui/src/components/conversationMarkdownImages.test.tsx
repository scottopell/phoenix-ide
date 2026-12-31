import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ConversationMarkdownImage } from './conversationMarkdown';
import { CONVERSATION_MARKDOWN_URL_TRANSFORM, createConversationMarkdownComponents } from './conversationMarkdownImages';
import { MarkdownRenderer } from './MarkdownRenderer';
import { MarkdownViewerBody } from './viewer/MarkdownViewerBody';

function conversationImage(markdown: string, rootDir?: string) {
  return (
    <MarkdownRenderer
      mode="conversation"
      components={createConversationMarkdownComponents({ rootDir })}
      urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
    >
      {markdown}
    </MarkdownRenderer>
  );
}

it('resolves Markdown file images from the document directory, not the workspace root', () => {
  render(
    <MarkdownViewerBody
      content={'![Sibling](./chart%20one.svg?rev=2#detail)\n\n![Parent](../assets/overview.png#top)\n\n![Punctuation](./what%3F%23.svg#detail)'}
      rootDir="/workspace"
      baseFilePath="/workspace/docs%20archive/guides/reference.md"
      modifiedLines={new Set()}
      highlightedLine={null}
      registerLineRef={() => {}}
    />,
  );

  expect(screen.getByRole('img', { name: 'Sibling' })).toHaveAttribute('src', '/preview/workspace/docs%2520archive/guides/chart%20one.svg?rev=2#detail');
  expect(screen.getByRole('img', { name: 'Parent' })).toHaveAttribute('src', '/preview/workspace/docs%2520archive/assets/overview.png#top');
  expect(screen.getByRole('img', { name: 'Punctuation' })).toHaveAttribute('src', '/preview/workspace/docs%2520archive/guides/what%3F%23.svg#detail');
});

describe('conversation Markdown images', () => {
  it('still resolves relative paths from the conversation root without widening preview access', () => {
    render(conversationImage('![Overview](./assets/overview.svg)', '/workspace/'));
    expect(screen.getByRole('img', { name: 'Overview' })).toHaveAttribute('src', '/preview/workspace/assets/overview.svg');
  });

  it.each(['https://example.com/chart.svg', 'data:image/png;base64,AAAA'])('preserves already supported sources: %s', (src) => {
    render(conversationImage(`![Chart](${src})`, '/workspace'));
    expect(screen.getByRole('img', { name: 'Chart' })).toHaveAttribute('src', src);
  });

  it.each([
    'assets/graph.svg',
    'data:image/svg+xml;base64,AAAA',
    'attachment:///tmp/arbitrary.svg',
  ])('shows alt text without loading an unavailable source: %s', (src) => {
    const { container } = render(conversationImage(`![Graph](${src})`));
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getByText('Image unavailable: Graph.')).toBeVisible();
  });

  it('preserves query and fragment on absolute local image targets', () => {
    render(conversationImage('![Chart](/workspace/what%3F%23.svg?rev=2#detail)', '/workspace'));
    expect(screen.getByRole('img', { name: 'Chart' })).toHaveAttribute('src', '/preview/workspace/what%3F%23.svg?rev=2#detail');
  });

  it('does not forward the preview access parameter from an ordinary file URL', () => {
    render(conversationImage('![Chart](./chart.svg?%63wd=/other&rev=2#detail)', '/workspace'));
    expect(screen.getByRole('img', { name: 'Chart' })).toHaveAttribute('src', '/preview/workspace/chart.svg?rev=2#detail');
  });

  it('replaces both failed preview placeholders with named, readable fallbacks', () => {
    render(conversationImage('## First drawing\n\n![First](/tmp/first.svg)\n\n## Second drawing\n\n![Second](/tmp/second.svg)', '/workspace'));
    for (const name of ['First', 'Second']) {
      expect(screen.getByRole('heading', { name: `${name} drawing` })).toBeVisible();
      const image = screen.getByRole('img', { name });
      expect(image).toHaveAttribute('src', `/preview/tmp/${name.toLowerCase()}.svg`);
      fireEvent.error(image);
      expect(screen.queryByRole('img', { name })).not.toBeInTheDocument();
      expect(screen.getByText(`Image unavailable: ${name}. Check that the file exists in a folder Phoenix can preview.`)).toBeVisible();
    }
  });

  it('explains a failed local preview and tries a new source after the failure', () => {
    const { rerender } = render(<ConversationMarkdownImage alt="Graph" src="/preview/workspace/graph.svg" />);
    fireEvent.error(screen.getByRole('img', { name: 'Graph' }));

    expect(screen.queryByRole('img', { name: 'Graph' })).not.toBeInTheDocument();
    expect(screen.getByText('Image unavailable: Graph. Check that the file exists in a folder Phoenix can preview.')).toBeVisible();

    rerender(<ConversationMarkdownImage alt="Graph" src="/preview/workspace/replacement.svg" />);
    expect(screen.getByRole('img', { name: 'Graph' })).toHaveAttribute('src', '/preview/workspace/replacement.svg');
  });
});
