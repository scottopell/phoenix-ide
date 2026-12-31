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
      content={'![Sibling](./chart%20one.svg)\n\n![Parent](../assets/overview.png)'}
      rootDir="/workspace"
      baseFilePath="/workspace/docs%20archive/guides/reference.md"
      modifiedLines={new Set()}
      highlightedLine={null}
      registerLineRef={() => {}}
    />,
  );

  expect(screen.getByRole('img', { name: 'Sibling' })).toHaveAttribute('src', '/preview/workspace/docs%2520archive/guides/chart%20one.svg');
  expect(screen.getByRole('img', { name: 'Parent' })).toHaveAttribute('src', '/preview/workspace/docs%2520archive/assets/overview.png');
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

  it('explains a failed local preview and tries a new source after the failure', () => {
    const { rerender } = render(<ConversationMarkdownImage alt="Graph" src="/preview/workspace/graph.svg" />);
    fireEvent.error(screen.getByRole('img', { name: 'Graph' }));

    expect(screen.queryByRole('img', { name: 'Graph' })).not.toBeInTheDocument();
    expect(screen.getByText('Image unavailable: Graph. Check that the file exists in a folder Phoenix can preview.')).toBeVisible();

    rerender(<ConversationMarkdownImage alt="Graph" src="/preview/workspace/replacement.svg" />);
    expect(screen.getByRole('img', { name: 'Graph' })).toHaveAttribute('src', '/preview/workspace/replacement.svg');
  });
});
