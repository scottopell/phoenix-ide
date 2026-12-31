import { useState } from 'react';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ViewerSlotProvider, useViewerSlotData } from '../../contexts/ViewerSlotContext';
import { FileBrowserOverlay } from './FileBrowserOverlay';

function Browser({ canOpenWorkspaceDiff, onFileSelect }: {
  canOpenWorkspaceDiff: boolean;
  onFileSelect: (filePath: string, rootDir: string) => void;
}) {
  const [isOpen, setIsOpen] = useState(true);
  const slot = useViewerSlotData();
  return (
    <>
      <FileBrowserOverlay
        isOpen={isOpen}
        rootPath="/repo"
        conversationId="mobile-example"
        onFileSelect={onFileSelect}
        onClose={() => setIsOpen(false)}
        canOpenWorkspaceDiff={canOpenWorkspaceDiff}
      />
      {slot.kind === 'diff' && <div>{`${slot.target} diff (${slot.presentation})`}</div>}
    </>
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe('FileBrowserOverlay', () => {
  it.each([true, false])('lists and opens files without Git requests (diff capability=%s)', async (canOpenWorkspaceDiff) => {
    const fetchMock = vi.fn(async (input: string) => {
      const pathname = new URL(input, 'http://localhost').pathname;
      if (pathname !== '/api/files/list') return { ok: false, json: async () => ({ error: 'Unexpected request' }) };
      return {
        ok: true,
        json: async () => ({ items: [{
          name: 'notes.md', path: '/repo/notes.md', is_directory: false,
          viewer: { kind: 'text', category: 'markdown' }, is_gitignored: true,
        }] }),
      };
    });
    vi.stubGlobal('fetch', fetchMock);
    const onFileSelect = vi.fn();
    render(
      <MemoryRouter>
        <ViewerSlotProvider browserSessionActive={false}>
          <Browser canOpenWorkspaceDiff={canOpenWorkspaceDiff} onFileSelect={onFileSelect} />
        </ViewerSlotProvider>
      </MemoryRouter>,
    );

    fireEvent.click(await screen.findByText('notes.md'));
    expect(onFileSelect).toHaveBeenCalledWith('/repo/notes.md', '/repo');
    expect(fetchMock.mock.calls.map(([url]) => new URL(url, 'http://localhost').pathname)).toEqual(['/api/files/list']);
    expect(screen.queryByLabelText(/git status/i)).not.toBeInTheDocument();

    if (canOpenWorkspaceDiff) {
      fireEvent.click(screen.getByRole('button', { name: 'Open Workspace Diff' }));
      expect(await screen.findByText('workspace diff (fullscreen)')).toBeInTheDocument();
      expect(screen.queryByText('notes.md')).not.toBeInTheDocument();
    } else {
      expect(screen.queryByRole('button', { name: 'Open Workspace Diff' })).not.toBeInTheDocument();
    }
  });
});
