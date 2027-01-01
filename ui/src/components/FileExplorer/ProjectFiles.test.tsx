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
  const fetcher = vi.fn(async (input: string) => {
    const query = new URL(input, 'http://localhost').searchParams;
    if (query.has('text')) return new Response(JSON.stringify({ kind: 'text', text: 'authorized text' }), { status });
    if (query.has('root')) return Response.json({ kind: 'directory', entries: [{ name: 'note.txt', directory: false }] });
    return Response.json({ kind: 'roots', roots: [{ ordinal: 0, label: 'Verified checkout' }] });
  });
  vi.stubGlobal('fetch', fetcher);
  return { fetcher, deny: (code: number) => { status = code; } };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe('Project files session', () => {
  it.each([401, 403, 404])('discards visible preview state and hidden directory cache on %s', async status => {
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
