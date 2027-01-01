import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ProjectFiles } from './ProjectFiles';

function openDirectory(label: string) {
  const details = screen.getByText(label).closest('details')!;
  details.open = true;
  fireEvent(details, new Event('toggle'));
}

function mockFiles() {
  let status = 200;
  let finishDirectory: (response: Response) => void = () => {};
  const pendingDirectory = new Promise<Response>(resolve => { finishDirectory = resolve; });
  const fetcher = vi.fn(async (input: string) => {
    const query = new URL(input, 'http://localhost').searchParams;
    if (query.has('text')) return new Response(JSON.stringify({ kind: 'text', text: 'authorized text' }), { status });
    if (query.get('path') === 'pending') return pendingDirectory;
    if (query.has('root')) return Response.json({ kind: 'directory', entries: [
      { name: 'note.txt', directory: false }, { name: 'pending', directory: true },
    ] });
    return Response.json({ kind: 'roots', roots: [{ ordinal: 0, label: 'Verified checkout' }] });
  });
  vi.stubGlobal('fetch', fetcher);
  return { fetcher, finishDirectory, deny: (code: number) => { status = code; } };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe('Project files session', () => {
  it('transfers focus to Back and returns it to the originating file', async () => {
    mockFiles();
    render(<ProjectFiles memberId="member" />);
    await screen.findByText('Verified checkout');
    openDirectory('Verified checkout');
    const file = await screen.findByRole('button', { name: 'note.txt' });
    file.focus();
    fireEvent.click(file);
    const back = screen.getByRole('button', { name: 'Back to Project files' });
    expect(back).toHaveFocus();
    fireEvent.click(back);
    expect(file).toHaveFocus();
  });

  it('does not steal external focus when a preview read is denied', async () => {
    const { deny } = mockFiles();
    deny(404);
    render(<><button type="button">Outside</button><ProjectFiles memberId="member" /></>);
    await screen.findByText('Verified checkout');
    openDirectory('Verified checkout');
    fireEvent.click(await screen.findByRole('button', { name: 'note.txt' }));
    const outside = screen.getByRole('button', { name: 'Outside' });
    outside.focus();
    await screen.findByText(/Project files unavailable/);
    expect(outside).toHaveFocus();
  });

  it.each([401, 403, 404])('clears a visible preview when an outstanding directory read returns %s', async status => {
    const { fetcher, finishDirectory } = mockFiles();
    render(<ProjectFiles memberId="member" />);
    await screen.findByText('Verified checkout');
    openDirectory('Verified checkout');
    await screen.findByText('pending');
    openDirectory('pending');
    await waitFor(() => expect(fetcher.mock.calls.some(([url]) => url.endsWith('path=pending'))).toBe(true));
    fireEvent.click(screen.getByRole('button', { name: 'note.txt' }));
    expect(await screen.findByText('authorized text')).toBeVisible();
    expect(screen.getByText('Verified checkout')).not.toBeVisible();
    expect(screen.getByRole('button', { name: 'Back to Project files' })).toBeVisible();

    finishDirectory(new Response(null, { status }));
    await screen.findByText(/Project files unavailable/);
    expect(screen.getByRole('region', { name: 'Project files' })).toHaveFocus();
    expect(screen.queryByText('authorized text')).toBeNull();
    expect(screen.queryByText('Verified checkout')).toBeNull();
    expect(screen.queryByText('note.txt')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Back to Project files', hidden: true })).toBeNull();
    expect(fetcher.mock.calls.every(([url]) => url.startsWith('/api/managed-projects/members/member/files'))).toBe(true);
  });

  it.each([401, 403, 404])('discards the Back cache when reopening a file returns %s', async status => {
    const { deny, fetcher } = mockFiles();
    render(<ProjectFiles memberId="member" />);
    await screen.findByText('Verified checkout');
    openDirectory('Verified checkout');
    fireEvent.click(await screen.findByRole('button', { name: 'note.txt' }));
    await screen.findByText('authorized text');
    fireEvent.click(screen.getByRole('button', { name: 'Back to Project files' }));
    deny(status);
    fireEvent.click(screen.getByRole('button', { name: 'note.txt' }));
    await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Project files unavailable.'));
    expect(screen.queryByText('Verified checkout')).toBeNull();
    expect(screen.queryByText('note.txt')).toBeNull();
    expect(screen.queryByText('authorized text')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Back to Project files' })).toBeNull();
    expect(fetcher.mock.calls.every(([url]) => url.startsWith('/api/managed-projects/members/member/files'))).toBe(true);
  });
});
