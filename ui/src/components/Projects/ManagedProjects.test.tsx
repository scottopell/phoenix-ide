import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { ManagedProjectRecoveryReview } from './ManagedProjects';

const roots: [string, string][] = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

describe('managed Project recovery review', () => {
  it('shows the original and changed recipe without replacing the request', async () => {
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: async () => [{ id: 'p', name: 'Project', checkout_one: '/first', checkout_two: '/changed', shared_folder: '/shared' }] });
    vi.stubGlobal('fetch', fetchMock);
    render(<ManagedProjectRecoveryReview projectId="p" expectedRoots={roots} />);
    fireEvent.click(screen.getByRole('button', { name: 'Review saved and current Project' }));
    expect(await screen.findByText('Git checkout 2: saved /second; current /changed')).toBeInTheDocument();
    expect(screen.getByText(/original request remains|different Project cannot replace/i)).toBeInTheDocument();
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith('/api/managed-projects');
  });

  it('reports an archived or otherwise unavailable Project without inventing a current recipe', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => [] }));
    render(<ManagedProjectRecoveryReview projectId="p" expectedRoots={roots} />);
    fireEvent.click(screen.getByRole('button', { name: 'Review saved and current Project' }));
    expect(await screen.findByText(/archived, unavailable, or unsupported/)).toBeInTheDocument();
    expect(screen.getByText('Git checkout 2: saved /second')).toBeInTheDocument();
    expect(screen.queryByText(/current \/changed/)).not.toBeInTheDocument();
  });
});
