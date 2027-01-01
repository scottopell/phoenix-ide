import { useState } from 'react';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { FileBrowserOverlay } from './FileBrowserOverlay';
import { gateProjectGrounding } from './groundingContext';

function Browser({ onFileSelect }: {
  onFileSelect: (filePath: string, rootDir: string) => void;
}) {
  const [isOpen, setIsOpen] = useState(true);
  return (
    <>
      <FileBrowserOverlay
        isOpen={isOpen}
        rootPath="/repo"
        conversationId="mobile-example"
        onFileSelect={onFileSelect}
        onClose={() => setIsOpen(false)}
      />
    </>
  );
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe('FileBrowserOverlay', () => {
  it('clears the Project preview and tree on readiness loss and reloads only fresh roots', async () => {
    const fetcher = vi.fn(async (url: string) => {
      const query = new URL(url, 'http://localhost').searchParams;
      if (query.has('text')) return Response.json({ kind: 'text', text: 'Live preview' });
      if (query.has('root')) return Response.json({ kind: 'directory', entries: [{ name: 'note', directory: false }] });
      return Response.json({ kind: 'roots', roots: [{ ordinal: 0, label: 'Member checkout' }] });
    });
    vi.stubGlobal('fetch', fetcher);
    const onClose = vi.fn();
    function Surface({ live }: { live: boolean }) {
      return <MemoryRouter>
        <FileBrowserOverlay isOpen rootPath="/ordinary" conversationId="member"
          grounding={gateProjectGrounding({ kind: 'project_member', memberId: 'member' },
            { conversationId: 'member', confirmedLive: live })}
          onClose={onClose} onFileSelect={() => {}} />
      </MemoryRouter>;
    }
    const { rerender } = render(<Surface live />);
    const close = screen.getByRole('button', { name: 'Close' });
    expect(close).toHaveFocus();
    const dialog = screen.getByRole('dialog', { name: 'Browse Project files' });
    expect(dialog).toHaveAttribute('open');
    fireEvent(dialog, new Event('cancel', { cancelable: true }));
    expect(onClose).toHaveBeenCalledOnce();
    const summary = await screen.findByText('Member checkout');
    const details = summary.closest('details')!;
    details.open = true;
    fireEvent(details, new Event('toggle'));
    fireEvent.click(await screen.findByRole('button', { name: 'note' }));
    expect(await screen.findByText('Live preview')).toBeVisible();
    expect(summary).not.toBeVisible();
    expect(screen.getByRole('button', { name: 'Back to Project files' })).toBeVisible();

    rerender(<Surface live={false} />);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.queryByText('Member checkout')).toBeNull();
    expect(screen.queryByText('Live preview')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Back to Project files', hidden: true })).toBeNull();
    expect(fetcher).toHaveBeenCalledTimes(3);

    rerender(<Surface live />);
    expect(await screen.findByText('Member checkout')).toBeVisible();
    expect(screen.queryByText('Live preview')).toBeNull();
    expect(screen.queryByText('note')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Back to Project files' })).toBeNull();
    const urls = fetcher.mock.calls.map(([url]) => url);
    expect(urls).toHaveLength(4);
    expect(urls.every(url => new URL(url, 'http://localhost').pathname === '/api/managed-projects/members/member/files')).toBe(true);
    expect(urls[3]).toBe(urls[0]);
  });

  it('lists and opens files without Git requests or a workspace diff action', async () => {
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
        <Browser onFileSelect={onFileSelect} />
      </MemoryRouter>,
    );

    fireEvent.click(await screen.findByText('notes.md'));
    expect(onFileSelect).toHaveBeenCalledWith('/repo/notes.md', '/repo');
    expect(fetchMock.mock.calls.map(([url]) => new URL(url, 'http://localhost').pathname)).toEqual(['/api/files/list']);
    expect(screen.queryByLabelText(/git status/i)).not.toBeInTheDocument();

    expect(screen.queryByRole('button', { name: 'Open Workspace Diff' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(screen.queryByText('notes.md')).not.toBeInTheDocument();
  });
});
