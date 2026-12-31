import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, useLocation } from 'react-router-dom';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { MarkdownRenderer } from './MarkdownRenderer';
import { CONVERSATION_MARKDOWN_URL_TRANSFORM, createConversationMarkdownComponents } from './conversationMarkdownImages';
import { FileExplorerProvider } from './FileExplorer';
import { useFileExplorer } from '../hooks/useFileExplorer';
import { ViewerSlotProvider } from '../contexts/ViewerSlotContext';
import { ReviewNotesProvider } from '../contexts/ReviewNotesContext';
import { FileViewer } from './FileViewer';
import { MessageViewer } from './MessageViewer';
import { TaskApprovalReader } from './TaskApprovalReader';
import { QuestionPanel } from './QuestionPanel';
import { ChainQaColumn } from './ChainQaColumn';
import { ConversationEventCard } from './ConversationEventCard';
import { ConversationReturnBreadcrumb } from './ConversationReturnBreadcrumb';
import { ConversationTrailButtons } from './ConversationTrailButtons';
import { AgentMessage } from './MessageComponents';
import { StreamingBlocks } from './StreamingMessage';
import { useConversationTrailRouting } from '../hooks/useConversationTrailRouting';
import { resetConversationTrailForTests } from '../conversation/conversationTrail';
import { classifyConversationLink } from '../utils/conversationLinks';
import { resolveFilePathAgainstRoot } from '../utils/filePathTarget';
import type { Message } from '../api';

interface SharedLinkCase {
  id: string;
  label: string;
  href: string;
  web_kind: 'app_route' | 'file_path' | 'external' | 'same_conversation_message' | 'unsupported';
  web_destination?: string;
  web_file_path?: string;
  web_line?: number;
  web_end_line?: number;
  web_unsupported_scheme?: string;
}

interface SharedLinkMatrix {
  origin: string;
  peer_origin: string;
  coordinator_root: string;
  cases: SharedLinkCase[];
}

const MATRIX: SharedLinkMatrix = JSON.parse(
  readFileSync(resolve(process.cwd(), '../fixtures/conversation-links/matrix.json'), 'utf8'),
) as SharedLinkMatrix;

function LocationProbe() {
  const location = useLocation();
  return <output data-testid="location">{`${location.pathname}${location.search}${location.hash}`}</output>;
}

function ActiveFileViewerHost({
  markdown,
  rootDir,
}: {
  markdown: string;
  rootDir: string;
}) {
  const fileExplorer = useFileExplorer();
  const handleFileClick = (filePath: string, line?: number, endLine?: number) => {
    const fullPath = resolveFilePathAgainstRoot(filePath, rootDir);
    if (line !== undefined && line > 0) {
      if (endLine !== undefined && endLine >= line) {
        fileExplorer.openFile(fullPath, rootDir, { kind: 'range', startLine: line, endLine });
      } else {
        fileExplorer.openFile(fullPath, rootDir, { kind: 'line', lineNumber: line });
      }
      return;
    }
    fileExplorer.openFile(fullPath, rootDir);
  };
  return (
    <>
      <MarkdownRenderer
        mode="conversation"
        components={createConversationMarkdownComponents({ rootDir, onFileClick: handleFileClick })}
        urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
      >
        {markdown}
      </MarkdownRenderer>
      {fileExplorer.openFileState && (
        <FileViewer
          filePath={fileExplorer.openFileState.path}
          rootDir={fileExplorer.openFileState.rootDir}
          focus={fileExplorer.openFileState.focus}
          onClose={fileExplorer.closeFile}
          onSendNotes={() => {}}
          inline
        />
      )}
      <LocationProbe />
    </>
  );
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetConversationTrailForTests();
  sessionStorage.clear();
});

describe('Shared cross-platform link navigation matrix', () => {
  it.each(MATRIX.cases)('matches shared contract for $id', (entry) => {
    const rewritten = entry.href.startsWith('@conv:')
      ? `/c/${entry.href.slice('@conv:'.length)}`
      : entry.href.startsWith('@transcript:')
        ? (() => {
            const [row, hash] = entry.href.slice('@transcript:'.length).split('#');
            return `/transcript?source_transcript=${encodeURIComponent(row ?? '')}${hash ? `#${hash}` : ''}`;
          })()
        : entry.href;

    const classified = classifyConversationLink(rewritten, {
      currentOrigin: MATRIX.origin,
      currentPathname: '/global/coordinator',
    });

    expect(classified.kind).toBe(entry.web_kind);
    if (classified.kind === 'app_route' && entry.web_destination) {
      expect(classified.to).toBe(entry.web_destination);
    }
    if (classified.kind === 'file_path') {
      expect(classified.filePath).toBe(entry.web_file_path);
      expect(classified.line).toBe(entry.web_line);
      expect(classified.endLine).toBe(entry.web_end_line);
    }
    if (classified.kind === 'same_conversation_message' && entry.web_destination) {
      expect(classified.hash).toBe(entry.web_destination);
    }
    if (classified.kind === 'unsupported' && entry.web_unsupported_scheme) {
      expect(classified.scheme).toBe(entry.web_unsupported_scheme);
    }
  });
});

describe('Reported desktop file:// symptom & authorized document opening', () => {
  it('renders file:/// coordinator evidence links as non-navigable unsupported text instead of <a href="">', () => {
    const markdown = [
      'Two architecture docs:',
      '- [The permission model](file:///Users/example/.phoenix-ide/coordinator/evidence/example/permissions.md)',
      '- [The Phoenix mapping](file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md)',
    ].join('\n');

    const fetchSpy = vi.spyOn(globalThis, 'fetch');

    render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <ViewerSlotProvider browserSessionActive={false}>
          <FileExplorerProvider>
            <ActiveFileViewerHost markdown={markdown} rootDir={MATRIX.coordinator_root} />
          </FileExplorerProvider>
        </ViewerSlotProvider>
      </MemoryRouter>,
    );

    expect(screen.queryAllByRole('link')).toHaveLength(0);
    expect(document.querySelectorAll('a')).toHaveLength(0);

    for (const label of ['The permission model', 'The Phoenix mapping']) {
      const node = screen.getByText(label);
      expect(node.tagName).toBe('SPAN');
      expect(node).toHaveAttribute('data-unsupported-link', 'true');
      expect(node).toHaveAttribute('data-unsupported-scheme', 'file');
      expect(node.getAttribute('title')).toMatch(/file:\/\//i);
      fireEvent.click(node);
    }

    expect(screen.getByTestId('location')).toHaveTextContent('/global/coordinator');
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it('opens a relative Coordinator evidence document and follows a sibling document link to real rendered content', async () => {
    const designPath = '/Users/example/.phoenix-ide/coordinator/evidence/example/design.md';
    const permissionsPath = '/Users/example/.phoenix-ide/coordinator/evidence/example/permissions.md';

    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === `/api/files/read?path=${encodeURIComponent(designPath)}`) {
        return new Response(
          JSON.stringify({
            kind: 'text',
            content: '# Phoenix Mapping\n\nSee [The permission model](./permissions.md) for boundary details.\n',
            encoding: 'utf-8',
            category: 'markdown',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url === `/api/files/read?path=${encodeURIComponent(permissionsPath)}`) {
        return new Response(
          JSON.stringify({
            kind: 'text',
            content: '# Permission Model\n\nCoordinator evidence stays contained inside the server home.\n',
            encoding: 'utf-8',
            category: 'markdown',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response(JSON.stringify({ error: 'File does not exist' }), { status: 404 });
    });

    render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <ReviewNotesProvider scopeKey="coordinator-test">
          <ViewerSlotProvider browserSessionActive={false}>
            <FileExplorerProvider>
              <ActiveFileViewerHost
                markdown="Review [The Phoenix mapping](evidence/example/design.md) first."
                rootDir={MATRIX.coordinator_root}
              />
            </FileExplorerProvider>
          </ViewerSlotProvider>
        </ReviewNotesProvider>
      </MemoryRouter>,
    );

    // Click the relative evidence link in the assistant message and verify the actual document renders.
    fireEvent.click(screen.getByRole('button', { name: 'The Phoenix mapping' }));

    expect(await screen.findByRole('heading', { name: 'Phoenix Mapping' })).toBeInTheDocument();
    expect(fetchSpy).toHaveBeenCalledWith(`/api/files/read?path=${encodeURIComponent(designPath)}`);

    // Follow a relative Markdown link inside the opened FileViewer document to its sibling document.
    fireEvent.click(screen.getByRole('button', { name: 'The permission model' }));

    expect(await screen.findByRole('heading', { name: 'Permission Model' })).toBeInTheDocument();
    expect(screen.getByText(/Coordinator evidence stays contained/i)).toBeInTheDocument();
    expect(fetchSpy).toHaveBeenCalledWith(`/api/files/read?path=${encodeURIComponent(permissionsPath)}`);
  });

  it('preserves Unicode heading anchors in FileViewer Markdown and scrolls on both raw and percent-encoded hash clicks', async () => {
    const unicodeDocPath = '/Users/example/.phoenix-ide/coordinator/evidence/example/unicode.md';
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === `/api/files/read?path=${encodeURIComponent(unicodeDocPath)}`) {
        return new Response(
          JSON.stringify({
            kind: 'text',
            content: [
              'Jump to [概要へ](#概要) or [Résumé](#r%C3%A9sum%C3%A9) or [Mixed Case](#R%C3%A9sum%C3%A9).',
              '',
              '## 概要',
              '',
              '日本語セクション。',
              '',
              '## Résumé',
              '',
              'Accented section.',
            ].join('\n'),
            encoding: 'utf-8',
            category: 'markdown',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response(JSON.stringify({ error: 'File does not exist' }), { status: 404 });
    });

    const scrolledIds: string[] = [];
    const scrollSpy = vi.spyOn(HTMLElement.prototype, 'scrollIntoView').mockImplementation(function (this: HTMLElement) {
      scrolledIds.push(this.id);
    });

    render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <ReviewNotesProvider scopeKey="unicode-heading-test">
          <ViewerSlotProvider browserSessionActive={false}>
            <FileExplorerProvider>
              <ActiveFileViewerHost
                markdown="Open [Unicode doc](evidence/example/unicode.md)."
                rootDir={MATRIX.coordinator_root}
              />
            </FileExplorerProvider>
          </ViewerSlotProvider>
        </ReviewNotesProvider>
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Unicode doc' }));

    const cjkHeading = await screen.findByRole('heading', { name: '概要' });
    const accentedHeading = screen.getByRole('heading', { name: 'Résumé' });
    expect(cjkHeading).toHaveAttribute('id', '概要');
    expect(accentedHeading).toHaveAttribute('id', 'résumé');

    fireEvent.click(screen.getByRole('link', { name: '概要へ' }));
    fireEvent.click(screen.getByRole('link', { name: 'Résumé' }));
    fireEvent.click(screen.getByRole('link', { name: 'Mixed Case' }));

    expect(scrollSpy).toHaveBeenCalledTimes(3);
    expect(scrolledIds).toEqual(['概要', 'résumé', 'résumé']);
  });

  it('preserves GFM footnote forward and back reference anchors pointing to real DOM targets without target="_blank"', () => {
    const markdown = [
      'Phoenix supports footnotes[^design] while rejecting [unknown fragments](#unknown-heading).',
      '',
      '[^design]: Grounded design note.',
    ].join('\n');

    render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <MarkdownRenderer
          mode="conversation"
          components={createConversationMarkdownComponents({})}
          urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
        >
          {markdown}
        </MarkdownRenderer>
      </MemoryRouter>,
    );

    const forwardLink = document.querySelector<HTMLAnchorElement>('a[data-footnote-ref]');
    const backLink = document.querySelector<HTMLAnchorElement>('a[data-footnote-backref]');
    expect(forwardLink).not.toBeNull();
    expect(backLink).not.toBeNull();

    const forwardHref = forwardLink!.getAttribute('href');
    const backHref = backLink!.getAttribute('href');
    expect(forwardHref).toMatch(/^#user-content-md-[a-z0-9_-]+-fn-/);
    expect(backHref).toMatch(/^#user-content-md-[a-z0-9_-]+-fnref-/);
    expect(forwardLink).not.toHaveAttribute('target');
    expect(backLink).not.toHaveAttribute('target');

    // Both forward and back hrefs resolve to real element IDs in the rendered document.
    expect(document.getElementById(forwardHref!.slice(1))).not.toBeNull();
    expect(document.getElementById(backHref!.slice(1))).not.toBeNull();

    // Non-footnote unknown fragments remain non-navigable unsupported spans.
    expect(screen.queryByRole('link', { name: 'unknown fragments' })).not.toBeInTheDocument();
    expect(screen.getByText('unknown fragments')).toHaveAttribute('data-unsupported-link', 'true');
  });

  it('scopes GFM footnote IDs, hrefs, backrefs, and aria-describedby per rendered Markdown block across multiple finalized and streaming messages', async () => {
    vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => {
      cb(0);
      return 1;
    });

    const msg1: Message = {
      message_id: 'msg-footnote-1',
      sequence_id: 1,
      conversation_id: 'conv-footnotes',
      message_type: 'agent',
      content: [{ type: 'text', text: 'First claim[^1].\n\n[^1]: Footnote belonging to message one.' }],
      created_at: '2026-12-28T00:00:00Z',
      event_presentation: null,
    };
    const msg2: Message = {
      message_id: 'msg-footnote-2',
      sequence_id: 2,
      conversation_id: 'conv-footnotes',
      message_type: 'agent',
      content: [{ type: 'text', text: 'Second claim[^1].\n\n[^1]: Footnote belonging to message two.' }],
      created_at: '2026-12-28T00:01:00Z',
      event_presentation: null,
    };

    render(
      <MemoryRouter initialEntries={['/c/conv-footnotes']}>
        <div data-testid="msg-1-wrap">
          <AgentMessage message={msg1} toolResults={new Map()} />
        </div>
        <div data-testid="msg-2-wrap">
          <AgentMessage message={msg2} toolResults={new Map()} />
        </div>
        <div data-testid="streaming-wrap">
          <StreamingBlocks text={'Streaming claim[^1].\n\n[^1]: Footnote belonging to streaming message.'} />
        </div>
      </MemoryRouter>,
    );

    const streamingWrap = screen.getByTestId('streaming-wrap');
    await screen.findByText(/Footnote belonging to streaming message\./);

    // Every generated ID across all three concurrent Markdown blocks must be globally unique.
    const allIds = [...document.querySelectorAll('[id]')].map((node) => node.id);
    expect(new Set(allIds).size).toBe(allIds.length);

    const cases = [
      { wrap: screen.getByTestId('msg-1-wrap'), expectedText: 'Footnote belonging to message one.' },
      { wrap: screen.getByTestId('msg-2-wrap'), expectedText: 'Footnote belonging to message two.' },
      { wrap: streamingWrap, expectedText: 'Footnote belonging to streaming message.' },
    ];

    const seenForwardHrefs = new Set<string>();
    const seenBackHrefs = new Set<string>();
    const seenLabelIds = new Set<string>();

    for (const { wrap, expectedText } of cases) {
      const forwardRef = wrap.querySelector<HTMLAnchorElement>('a[data-footnote-ref]');
      const backRef = wrap.querySelector<HTMLAnchorElement>('a[data-footnote-backref]');
      expect(forwardRef).not.toBeNull();
      expect(backRef).not.toBeNull();

      const forwardHref = forwardRef!.getAttribute('href')!;
      const backHref = backRef!.getAttribute('href')!;
      const describedBy = forwardRef!.getAttribute('aria-describedby')!;

      expect(forwardRef).not.toHaveAttribute('target');
      expect(backRef).not.toHaveAttribute('target');

      // document.getElementById must resolve inside THIS message's DOM subtree, never message 1's.
      const footnoteDef = document.getElementById(forwardHref.slice(1));
      expect(footnoteDef).not.toBeNull();
      expect(wrap.contains(footnoteDef)).toBe(true);
      expect(footnoteDef!.textContent).toContain(expectedText);

      const backTarget = document.getElementById(backHref.slice(1));
      expect(backTarget).toBe(forwardRef);
      expect(wrap.contains(backTarget)).toBe(true);

      const labelHeading = document.getElementById(describedBy);
      expect(labelHeading).not.toBeNull();
      expect(wrap.contains(labelHeading)).toBe(true);
      expect(labelHeading!.textContent).toBe('Footnotes');

      seenForwardHrefs.add(forwardHref);
      seenBackHrefs.add(backHref);
      seenLabelIds.add(describedBy);
    }

    expect(seenForwardHrefs.size).toBe(3);
    expect(seenBackHrefs.size).toBe(3);
    expect(seenLabelIds.size).toBe(3);
  });

  it('opens bare root-level filename-and-line links (README.md:10-24, main.rs:42) in FileViewer at the requested lines', async () => {
    const readmePath = '/Users/example/.phoenix-ide/coordinator/README.md';
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === `/api/files/read?path=${encodeURIComponent(readmePath)}`) {
        return new Response(
          JSON.stringify({
            kind: 'text',
            content: Array.from({ length: 30 }, (_, i) => `Line ${i + 1} of root README`).join('\n'),
            encoding: 'utf-8',
            category: 'markdown',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response(JSON.stringify({ error: 'File does not exist' }), { status: 404 });
    });

    render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <ReviewNotesProvider scopeKey="bare-filename-test">
          <ViewerSlotProvider browserSessionActive={false}>
            <FileExplorerProvider>
              <ActiveFileViewerHost
                markdown="Inspect [Root README](README.md:10-24) and [Entry](main.rs:42)."
                rootDir={MATRIX.coordinator_root}
              />
            </FileExplorerProvider>
          </ViewerSlotProvider>
        </ReviewNotesProvider>
      </MemoryRouter>,
    );

    const readmeBtn = screen.getByRole('button', { name: 'Root README' });
    expect(readmeBtn).toHaveAttribute('data-file-path', 'README.md');
    expect(readmeBtn).toHaveAttribute('data-file-line', '10');
    expect(readmeBtn).toHaveAttribute('data-file-end-line', '24');

    const mainBtn = screen.getByRole('button', { name: 'Entry' });
    expect(mainBtn).toHaveAttribute('data-file-path', 'main.rs');
    expect(mainBtn).toHaveAttribute('data-file-line', '42');

    fireEvent.click(readmeBtn);
    const focusBanner = await screen.findByText(/Showing the current file focused on lines/i);
    expect(focusBanner).toHaveTextContent('10–24');
    expect(screen.getByRole('region', { name: 'File viewer: README.md' })).toBeInTheDocument();
    expect(screen.getByTestId('location')).toHaveTextContent('line=10&endLine=24');
    expect(fetchSpy).toHaveBeenCalledWith(`/api/files/read?path=${encodeURIComponent(readmePath)}`);
  });

  it('preserves conversationReturnOrigin breadcrumb state when jumping via a same-conversation #message- anchor', () => {
    render(
      <MemoryRouter
        initialEntries={[{
          pathname: '/c/child',
          state: { conversationReturnOrigin: { kind: 'coordinator', href: '/global?viewer=inspect' } },
        }]}
      >
        <ConversationReturnBreadcrumb />
        <MarkdownRenderer
          mode="conversation"
          components={createConversationMarkdownComponents({})}
          urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
        >
          {'Jump to [Earlier turn](#message-turn-4).'}
        </MarkdownRenderer>
        <LocationProbe />
      </MemoryRouter>,
    );

    expect(screen.getByRole('link', { name: '← from: Ember' })).toHaveAttribute('href', '/global?viewer=inspect');

    fireEvent.click(screen.getByRole('link', { name: 'Earlier turn' }));
    expect(screen.getByTestId('location')).toHaveTextContent('/c/child#message-turn-4');
    expect(screen.getByRole('link', { name: '← from: Ember' })).toHaveAttribute('href', '/global?viewer=inspect');
  });
});

describe('Secondary Markdown surfaces, SPA route precedence, and security boundaries', () => {
  it('routes non-conversation Phoenix SPA routes in-app instead of misclassifying them as files', () => {
    const onFileClick = vi.fn();
    render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <MarkdownRenderer
          mode="conversation"
          components={createConversationMarkdownComponents({ onFileClick })}
          urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
        >
          {'Open [MCP settings](/settings/mcp) or [Codex login](/codex/login).'}
        </MarkdownRenderer>
        <LocationProbe />
      </MemoryRouter>,
    );

    const mcpLink = screen.getByRole('link', { name: 'MCP settings' });
    expect(mcpLink).toHaveAttribute('href', '/settings/mcp');
    expect(mcpLink).not.toHaveAttribute('target');
    fireEvent.click(mcpLink);
    expect(screen.getByTestId('location')).toHaveTextContent('/settings/mcp');
    expect(onFileClick).not.toHaveBeenCalled();
  });

  it('forces full browser load when navigating from /s/:token SharePage to an owner route', () => {
    render(
      <MemoryRouter initialEntries={['/s/share-token-123']}>
        <MarkdownRenderer
          mode="conversation"
          components={createConversationMarkdownComponents({})}
          urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
        >
          {'See [Internal conversation](/c/private-conv)'}
        </MarkdownRenderer>
        <LocationProbe />
      </MemoryRouter>,
    );

    const link = screen.getByRole('link', { name: 'Internal conversation' });
    expect(link).toHaveAttribute('href', '/c/private-conv');
    expect(link).not.toHaveAttribute('target');
    // Plain <a> without React Router SPA interception: preventDefault in a test
    // listener confirms React Router did NOT rewrite location client-side.
    const prevent = vi.fn((event: MouseEvent) => event.preventDefault());
    link.addEventListener('click', prevent);
    fireEvent.click(link);
    expect(prevent).toHaveBeenCalledOnce();
    expect(screen.getByTestId('location')).toHaveTextContent('/s/share-token-123');
  });

  it('wires conversation link rules into MessageViewer, TaskApprovalReader, QuestionPanel, and ChainQaColumn', () => {
    const sampleMarkdown = [
      '[Docs](https://example.com/docs)',
      '[Conv](@conv:58cff20d-81c3-4655-b9d8-61fe615bda28)',
      '[BadFile](file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md)',
    ].join(' ');

    const message: Message = {
      message_id: 'm1',
      sequence_id: 1,
      conversation_id: 'c1',
      message_type: 'agent',
      content: [{ type: 'text', text: sampleMarkdown }],
      created_at: '2026-12-28T00:00:00Z',
      event_presentation: null,
    };

    const view1 = render(
      <MemoryRouter initialEntries={['/c/current']}>
        <ReviewNotesProvider scopeKey="message-viewer-test">
          <MessageViewer sequenceId={1} messages={[message]} onClose={() => {}} inline />
        </ReviewNotesProvider>
      </MemoryRouter>,
    );
    expect(screen.getByRole('link', { name: 'Docs' })).toHaveAttribute('target', '_blank');
    expect(screen.getByRole('link', { name: 'Conv' })).toHaveAttribute('href', '/c/58cff20d-81c3-4655-b9d8-61fe615bda28');
    expect(screen.getByText('BadFile')).toHaveAttribute('data-unsupported-scheme', 'file');
    view1.unmount();

    const view2 = render(
      <MemoryRouter initialEntries={['/c/current']}>
        <TaskApprovalReader
          title="Plan"
          priority="p1"
          plan={sampleMarkdown}
          mutationEnabled={false}
          onApprove={() => {}}
          onReject={() => {}}
          onSendFeedback={() => {}}
        />
      </MemoryRouter>,
    );
    expect(screen.getByRole('link', { name: 'Docs' })).toHaveAttribute('target', '_blank');
    expect(screen.getByRole('link', { name: 'Conv' })).toHaveAttribute('href', '/c/58cff20d-81c3-4655-b9d8-61fe615bda28');
    expect(screen.getByText('BadFile')).toHaveAttribute('data-unsupported-scheme', 'file');
    view2.unmount();

    const view3 = render(
      <MemoryRouter initialEntries={['/c/current']}>
        <QuestionPanel
          questions={[{
            header: 'Choice',
            question: sampleMarkdown,
            options: [{ label: 'Yes', description: 'Proceed' }],
            multiSelect: false,
          }]}
          actions={{
            submitAnswers: vi.fn().mockResolvedValue(undefined),
            dismiss: vi.fn().mockResolvedValue(undefined),
            dismissedMessage: 'Dismissed',
            dismissConfirmMessage: 'Confirm dismiss',
          }}
          onAnswered={() => {}}
          onDismissed={() => {}}
          showToast={() => {}}
        />
      </MemoryRouter>,
    );
    expect(screen.getByRole('link', { name: 'Docs' })).toHaveAttribute('target', '_blank');
    expect(screen.getByRole('link', { name: 'Conv' })).toHaveAttribute('href', '/c/58cff20d-81c3-4655-b9d8-61fe615bda28');
    expect(screen.getByText('BadFile')).toHaveAttribute('data-unsupported-scheme', 'file');
    view3.unmount();

    const view4 = render(
      <MemoryRouter initialEntries={['/c/current']}>
        <ChainQaColumn
          chain={{
            root_conversation_id: 'root',
            members: [],
            qa_count: 1,
          } as never}
          persisted={[{
            id: 'qa1',
            chain_root_id: 'root',
            question: 'Where?',
            answer: sampleMarkdown,
            status: 'completed',
            created_at: '2026-12-28T00:00:00Z',
            updated_at: '2026-12-28T00:00:00Z',
            chain_depth_at_ask: 1,
          } as never]}
          inflight={[]}
          draft=""
          setDraft={() => {}}
          submitting={false}
          sseLost={false}
          onReask={() => {}}
          activeTextareaRef={{ current: null } as never}
          onRetryConnection={() => {}}
        />
      </MemoryRouter>,
    );
    expect(screen.getByRole('link', { name: 'Docs' })).toHaveAttribute('target', '_blank');
    expect(screen.getByRole('link', { name: 'Conv' })).toHaveAttribute('href', '/c/58cff20d-81c3-4655-b9d8-61fe615bda28');
    expect(screen.getByText('BadFile')).toHaveAttribute('data-unsupported-scheme', 'file');
    view4.unmount();
  });

  it('guards federated ConversationEventCard remote links and preserves ConversationReturnBreadcrumb with query params', () => {
    const view = render(
      <MemoryRouter initialEntries={[{ pathname: '/c/child', state: { conversationReturnOrigin: { kind: 'coordinator', href: '/global?viewer=inspect#message-1' } } }]}>
        <ConversationReturnBreadcrumb />
        <ConversationEventCard
          eventId="evt-1"
          originalText="remote"
          presentation={{
            status: 'federated_fact',
            event_id: 'evt-1',
            source_instance_id: 'peer-1',
            source_product_conversation_id: 'conv-1',
            subscription_id: 'sub-1',
            source_event_id: 'se-1',
            sequence: 1,
            source_transcript_id: 'tr-1',
            source_occurrence_kind: 'turn',
            source_occurrence_id: 'occ-1',
            source_generation: 1,
            occurred_at_us: 1_700_000_000_000_000,
            disposition: 'delivered',
            outcome: 'completed',
            ending_evidence: 'idle',
            navigation: { status: 'available', stable_url: 'https://peer.example:8031/c/conv-1', source_url: 'https://peer.example:8031/c/tr-1' },
          } as never}
        >
          {null}
        </ConversationEventCard>
        <ConversationEventCard
          eventId="evt-2"
          originalText="unsafe"
          presentation={{
            status: 'federated_fact',
            event_id: 'evt-2',
            source_instance_id: 'peer-unsafe',
            source_product_conversation_id: 'conv-2',
            subscription_id: 'sub-2',
            source_event_id: 'se-2',
            sequence: 2,
            source_transcript_id: 'tr-2',
            source_occurrence_kind: 'turn',
            source_occurrence_id: 'occ-2',
            source_generation: 1,
            occurred_at_us: 1_700_000_000_000_000,
            disposition: 'delivered',
            outcome: 'completed',
            ending_evidence: 'idle',
            navigation: { status: 'available', stable_url: 'javascript:alert(1)', source_url: 'file:///etc/passwd' },
          } as never}
        >
          {null}
        </ConversationEventCard>
      </MemoryRouter>,
    );

    const breadcrumb = screen.getByRole('link', { name: '← from: Ember' });
    expect(breadcrumb).toHaveAttribute('href', '/global?viewer=inspect#message-1');

    const safePeerLink = screen.getByRole('link', { name: 'Remote conversation · peer-1' });
    expect(safePeerLink).toHaveAttribute('href', 'https://peer.example:8031/c/conv-1');
    expect(safePeerLink).toHaveAttribute('target', '_blank');
    expect(safePeerLink).toHaveAttribute('rel', 'noopener noreferrer');

    expect(screen.queryByRole('link', { name: 'Remote conversation · peer-unsafe' })).not.toBeInTheDocument();
    expect(screen.getByText('Remote conversation · peer-unsafe')).toBeInTheDocument();
    view.unmount();
  });

  it('linkifies bare file paths with line numbers during streaming', async () => {
    const onOpenFile = vi.fn();
    vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => {
      cb(0);
      return 1;
    });
    render(
      <MemoryRouter initialEntries={['/c/work']}>
        <StreamingBlocks
          text="Check src/main.rs:42 and evidence/example/design.md#L10-L24."
          rootDir="/workspace"
          onOpenFile={onOpenFile}
        />
      </MemoryRouter>,
    );

    const mainBtn = await screen.findByRole('button', { name: 'src/main.rs:42' });
    fireEvent.click(mainBtn);
    expect(onOpenFile).toHaveBeenCalledWith('src/main.rs', 42, undefined);

    const designBtn = screen.getByRole('button', { name: 'evidence/example/design.md#L10-L24' });
    fireEvent.click(designBtn);
    expect(onOpenFile).toHaveBeenCalledWith('evidence/example/design.md', 10, 24);
  });

  it('integrates inline Markdown links, #message- jumps, web SPA routes, and rejected file:// links with conversation trail back/forward', () => {
    sessionStorage.clear();
    resetConversationTrailForTests();

    function TrailLinkHarness() {
      useConversationTrailRouting();
      return (
        <>
          <MarkdownRenderer
            mode="conversation"
            components={createConversationMarkdownComponents({})}
            urlTransform={CONVERSATION_MARKDOWN_URL_TRANSFORM}
          >
            {[
              '[BadFile](file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md)',
              '[Alpha](/c/alpha)',
              '[Turn 4](#message-turn-4)',
              '[MCP settings](/settings/mcp)',
              '[Exact turn](@transcript:row-1#message-m)',
            ].join(' ')}
          </MarkdownRenderer>
          <ConversationTrailButtons nameOf={(chat) => (chat.kind === 'ember' ? 'Ember' : `Chat ${chat.reference}`)} />
          <LocationProbe />
        </>
      );
    }

    render(
      <MemoryRouter initialEntries={['/global/coordinator']}>
        <TrailLinkHarness />
      </MemoryRouter>,
    );

    const backButton = () => screen.getByRole<HTMLButtonElement>('button', { name: /^Back/ });
    const forwardButton = () => screen.getByRole<HTMLButtonElement>('button', { name: /^Forward/ });
    expect(backButton().disabled).toBe(true);

    // Unsupported file:// link does not navigate or pollute the trail.
    fireEvent.click(screen.getByText('BadFile'));
    expect(screen.getByTestId('location')).toHaveTextContent('/global/coordinator');
    expect(backButton().disabled).toBe(true);

    // In-app conversation link pushes Ember onto Back; same-conversation #message- keeps one stop.
    fireEvent.click(screen.getByRole('link', { name: 'Alpha' }));
    expect(screen.getByTestId('location')).toHaveTextContent('/c/alpha');
    expect(backButton().disabled).toBe(false);

    fireEvent.click(screen.getByRole('link', { name: 'Turn 4' }));
    expect(screen.getByTestId('location')).toHaveTextContent('/c/alpha#message-turn-4');

    // Non-conversation SPA route leaves chat so Back returns to /c/alpha#message-turn-4, then Ember.
    fireEvent.click(screen.getByRole('link', { name: 'MCP settings' }));
    expect(screen.getByTestId('location')).toHaveTextContent('/settings/mcp');

    fireEvent.click(backButton());
    expect(screen.getByTestId('location')).toHaveTextContent('/c/alpha#message-turn-4');

    fireEvent.click(backButton());
    expect(screen.getByTestId('location')).toHaveTextContent('/global/coordinator');
    expect(backButton().disabled).toBe(true);

    fireEvent.click(forwardButton());
    expect(screen.getByTestId('location')).toHaveTextContent('/c/alpha#message-turn-4');

    // Typed @transcript citation also participates cleanly in trail back/forward.
    fireEvent.click(screen.getByRole('link', { name: 'Exact turn' }));
    expect(screen.getByTestId('location')).toHaveTextContent('/transcript?source_transcript=row-1#message-m');
    fireEvent.click(backButton());
    expect(screen.getByTestId('location')).toHaveTextContent('/c/alpha#message-turn-4');
    fireEvent.click(forwardButton());
    expect(screen.getByTestId('location')).toHaveTextContent('/transcript?source_transcript=row-1#message-m');
  });

  it('opens niche-extension sibling and parent-relative links with exact line focus from a viewed README in FileViewer', async () => {
    const workspaceRoot = '/example';
    const readmePath = '/example/project/turn/README.md';
    const mainBloodPath = '/example/project/turn/main.blood';
    const proofBloodPath = '/example/project/turn/proof.blood';
    const alliumPath = '/example/other-repo/specs/bedrock/bedrock.allium';
    const binaryPdfPath = '/example/project/turn/manual.pdf';
    const outsidePath = '/outside/secret.allium';

    const alliumContent = Array.from({ length: 1792 }, (_, idx) =>
      idx === 1787 ? 'rule TargetRule {' : `// bedrock line ${idx + 1}`,
    ).join('\n');

    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === `/api/files/read?path=${encodeURIComponent(readmePath)}`) {
        return new Response(
          JSON.stringify({
            kind: 'text',
            content: [
              '# Turn Artifact README',
              '',
              '- [main.blood](main.blood)',
              '- [proof.blood](proof.blood)',
              '- [Rule](../../other-repo/specs/bedrock/bedrock.allium#L1788)',
              '- [Manual PDF](manual.pdf)',
              '- [Escaped](../../../outside/secret.allium)',
              '- [Legacy file URL](file:///example/project/turn/main.blood)',
            ].join('\n'),
            encoding: 'utf-8',
            category: 'markdown',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url === `/api/files/read?path=${encodeURIComponent(mainBloodPath)}`) {
        return new Response(
          JSON.stringify({
            kind: 'text',
            content: 'fn main() -> Int { 0 }\n',
            encoding: 'utf-8',
            category: 'unknown',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url === `/api/files/read?path=${encodeURIComponent(proofBloodPath)}`) {
        return new Response(
          JSON.stringify({
            kind: 'text',
            content: 'theorem ok : True := trivial\n',
            encoding: 'utf-8',
            category: 'unknown',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url === `/api/files/read?path=${encodeURIComponent(alliumPath)}`) {
        return new Response(
          JSON.stringify({
            kind: 'text',
            content: alliumContent,
            encoding: 'utf-8',
            category: 'unknown',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url === `/api/files/read?path=${encodeURIComponent(binaryPdfPath)}`) {
        return new Response(
          JSON.stringify({ error: 'File appears to be binary or has invalid encoding' }),
          { status: 400, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url === `/api/files/read?path=${encodeURIComponent(outsidePath)}`) {
        return new Response(
          JSON.stringify({ error: 'File does not exist' }),
          { status: 404, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response(JSON.stringify({ error: 'Unexpected path' }), { status: 404 });
    });

    render(
      <MemoryRouter initialEntries={['/c/work']}>
        <ReviewNotesProvider scopeKey="rc60-readme-repro">
          <ViewerSlotProvider browserSessionActive={false}>
            <FileExplorerProvider>
              <ActiveFileViewerHost
                markdown="Open [Turn README](project/turn/README.md)."
                rootDir={workspaceRoot}
              />
            </FileExplorerProvider>
          </ViewerSlotProvider>
        </ReviewNotesProvider>
      </MemoryRouter>,
    );

    // 1. Open /example/project/turn/README.md from the conversation message.
    fireEvent.click(screen.getByRole('button', { name: 'Turn README' }));
    expect(await screen.findByRole('heading', { name: 'Turn Artifact README' })).toBeInTheDocument();

    // Unsupported file:// syntax inside the README stays non-navigable (never an <a> or file button).
    expect(screen.queryByRole('link', { name: 'Legacy file URL' })).not.toBeInTheDocument();
    expect(screen.getByText('Legacy file URL')).toHaveAttribute('data-unsupported-scheme', 'file');

    // 2. Click sibling [main.blood](main.blood) -> opens /example/project/turn/main.blood.
    fireEvent.click(screen.getByRole('button', { name: 'main.blood' }));
    await waitFor(() => {
      expect(screen.queryByText('Loading file...')).not.toBeInTheDocument();
      expect(screen.getByRole('region', { name: 'File viewer: main.blood' })).toBeInTheDocument();
      expect(screen.queryByText(/Failed to load file/i)).not.toBeInTheDocument();
    });
    expect(fetchSpy).toHaveBeenCalledWith(`/api/files/read?path=${encodeURIComponent(mainBloodPath)}`);
    expect(screen.getByTestId('location')).toHaveTextContent(encodeURIComponent(mainBloodPath));

    // Re-open README, then click sibling [proof.blood](proof.blood) -> opens /example/project/turn/proof.blood.
    fireEvent.click(screen.getByRole('button', { name: 'Turn README' }));
    expect(await screen.findByRole('heading', { name: 'Turn Artifact README' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'proof.blood' }));
    await waitFor(() => {
      expect(screen.queryByText('Loading file...')).not.toBeInTheDocument();
      expect(screen.getByRole('region', { name: 'File viewer: proof.blood' })).toBeInTheDocument();
      expect(screen.queryByText(/Failed to load file/i)).not.toBeInTheDocument();
    });
    expect(fetchSpy).toHaveBeenCalledWith(`/api/files/read?path=${encodeURIComponent(proofBloodPath)}`);

    // 3. Re-open README, click parent-relative [Rule](../../other-repo/specs/bedrock/bedrock.allium#L1788)
    // -> resolves to /example/other-repo/specs/bedrock/bedrock.allium with exact line=1788 focus.
    fireEvent.click(screen.getByRole('button', { name: 'Turn README' }));
    expect(await screen.findByRole('heading', { name: 'Turn Artifact README' })).toBeInTheDocument();
    const ruleButton = screen.getByRole('button', { name: 'Rule' });
    expect(ruleButton).toHaveAttribute('data-file-path', alliumPath);
    expect(ruleButton).toHaveAttribute('data-file-line', '1788');
    fireEvent.click(ruleButton);
    await waitFor(() => {
      expect(screen.queryByText('Loading file...')).not.toBeInTheDocument();
      expect(screen.getByRole('region', { name: 'File viewer: bedrock.allium' })).toBeInTheDocument();
      expect(screen.queryByText(/Failed to load file/i)).not.toBeInTheDocument();
    });
    expect(fetchSpy).toHaveBeenCalledWith(`/api/files/read?path=${encodeURIComponent(alliumPath)}`);
    expect(screen.getByTestId('location')).toHaveTextContent(`file=${encodeURIComponent(alliumPath)}`);
    expect(screen.getByTestId('location')).toHaveTextContent('line=1788');

    // 4. Unsupported binary file is valid syntax that surfaces explicit binary viewer error (HTTP 400).
    fireEvent.click(screen.getByRole('button', { name: 'Turn README' }));
    expect(await screen.findByRole('heading', { name: 'Turn Artifact README' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Manual PDF' }));
    expect(await screen.findByText(/File appears to be binary or has invalid encoding/i)).toBeInTheDocument();

    // 5. Inaccessible out-of-root file is valid syntax that surfaces explicit 404 error (distinct from binary & syntax).
    fireEvent.click(screen.getByRole('button', { name: 'Turn README' }));
    expect(await screen.findByRole('heading', { name: 'Turn Artifact README' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Escaped' }));
    expect(await screen.findByText(/File does not exist/i)).toBeInTheDocument();
    expect(fetchSpy).toHaveBeenCalledWith(`/api/files/read?path=${encodeURIComponent(outsidePath)}`);
  });

  it('linkifies slash-containing niche-extension paths in inline code and prose without blindly turning bare prose or identifiers into links', () => {
    const onOpenFile = vi.fn();
    const message: Message = {
      message_id: 'msg-inline-code-paths',
      sequence_id: 1,
      conversation_id: 'conv-paths',
      message_type: 'agent',
      content: [{
        type: 'text',
        text: [
          'Inspect `specs/bedrock/bedrock.allium#L1788`, `./main.blood:42`, and `../../other-repo/specs/bedrock/bedrock.allium#L1788`.',
          'Also see project/turn/proof.blood:10-24, ./.gitignore, and /example/project/turn/main.blood.',
          'Do not linkify bare main.blood, `self.value`, `obj.method`, foo/bar, true/false, or v1.0/v2.0.',
        ].join(' '),
      }],
      created_at: '2026-12-28T00:00:00Z',
      event_presentation: null,
    };

    render(
      <MemoryRouter initialEntries={['/c/conv-paths']}>
        <AgentMessage message={message} toolResults={new Map()} onOpenFile={onOpenFile} filePathRootDir="/example" />
      </MemoryRouter>,
    );

    const alliumBtn = screen.getByRole('button', { name: 'specs/bedrock/bedrock.allium#L1788' });
    fireEvent.click(alliumBtn);
    expect(onOpenFile).toHaveBeenCalledWith('specs/bedrock/bedrock.allium', new Set(), 1788, undefined);

    const bloodBtn = screen.getByRole('button', { name: './main.blood:42' });
    fireEvent.click(bloodBtn);
    expect(onOpenFile).toHaveBeenCalledWith('./main.blood', new Set(), 42, undefined);

    const parentBtn = screen.getByRole('button', { name: '../../other-repo/specs/bedrock/bedrock.allium#L1788' });
    fireEvent.click(parentBtn);
    expect(onOpenFile).toHaveBeenCalledWith('../../other-repo/specs/bedrock/bedrock.allium', new Set(), 1788, undefined);

    const rangeBtn = screen.getByRole('button', { name: 'project/turn/proof.blood:10-24' });
    fireEvent.click(rangeBtn);
    expect(onOpenFile).toHaveBeenCalledWith('project/turn/proof.blood', new Set(), 10, 24);

    const gitignoreBtn = screen.getByRole('button', { name: './.gitignore' });
    fireEvent.click(gitignoreBtn);
    expect(onOpenFile).toHaveBeenCalledWith('./.gitignore', new Set(), 0);

    const absBtn = screen.getByRole('button', { name: '/example/project/turn/main.blood' });
    fireEvent.click(absBtn);
    expect(onOpenFile).toHaveBeenCalledWith('/example/project/turn/main.blood', new Set(), 0);

    // Bare prose filenames, code identifiers, extensionless ratios, and numeric versions are NOT turned into links.
    for (const nonLink of ['main.blood', 'self.value', 'obj.method', 'foo/bar', 'true/false', 'v1.0/v2.0']) {
      expect(screen.queryByRole('button', { name: nonLink })).not.toBeInTheDocument();
      expect(screen.queryByRole('link', { name: nonLink })).not.toBeInTheDocument();
    }
    expect(screen.getByText('self.value').tagName).toBe('CODE');
    expect(screen.getByText('obj.method').tagName).toBe('CODE');
  });
});
