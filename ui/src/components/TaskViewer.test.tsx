import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, useLocation } from 'react-router-dom';
import { TaskViewer } from './TaskViewer';
import { repositoryDirectory } from '../newConversationDraft';
import type { TaskEntry } from '../api';

const { parent, active } = vi.hoisted(() => ({
  parent: { id: 'p', cwd: '/repo/.phoenix/worktrees/abc/sub', worktree_path: '/repo/.phoenix/worktrees/abc', archived: false, model: 'm' },
  active: { id: null as string | null },
}));
vi.mock('../conversation', () => ({ useConversationSnapshot: () => parent }));
vi.mock('../productCreationStore', () => ({ activeProductCreationRequestId: () => active.id }));

const DRAFT = 'phoenix-new-conversation-draft';
const CWD = 'phoenix-last-cwd';
const task = { id: '12345', priority: 'p1', status: 'ready', slug: 'fix', path: '/t.md' } as TaskEntry;
const Where = () => <output data-testid="where">{useLocation().pathname}</output>;
const fetchMock = vi.fn();

async function openTask() {
  render(<MemoryRouter initialEntries={['/c/p']}><Where /><TaskViewer task={task} activeSlug="p" onBack={() => {}} /></MemoryRouter>);
  const button = await screen.findByRole('button', { name: 'Start working' });
  await waitFor(() => expect(button).toBeEnabled());
  fireEvent.click(button);
}
const where = () => screen.getByTestId('where').textContent;

beforeEach(() => {
  localStorage.clear();
  active.id = null;
  fetchMock.mockReset().mockResolvedValue({ ok: true, json: async () => ({ kind: 'text', content: 'Do the thing' }) });
  vi.stubGlobal('fetch', fetchMock);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

describe('Start working', () => {
  it('prefills New with the prompt and the repository directory, and sends nothing', async () => {
    await openTask();
    expect(where()).toBe('/new');
    expect(localStorage.getItem(DRAFT)).toContain('Do the thing');
    expect(localStorage.getItem(CWD)).toBe('/repo');
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it('asks before replacing a different unsent draft, and keeps it on cancel', async () => {
    localStorage.setItem(DRAFT, 'my words');
    localStorage.setItem(CWD, '/mine');
    await openTask();
    expect(where()).toBe('/c/p');
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(localStorage.getItem(DRAFT)).toBe('my words');
    expect(localStorage.getItem(CWD)).toBe('/mine');
    expect(where()).toBe('/c/p');
    fireEvent.click(screen.getByRole('button', { name: 'Start working' }));
    fireEvent.click(screen.getByRole('button', { name: 'Replace draft' }));
    expect(localStorage.getItem(DRAFT)).toContain('Do the thing');
    expect(where()).toBe('/new');
  });

  it('does not touch the draft while a creation from New is unfinished', async () => {
    active.id = 'request';
    await openTask();
    expect(screen.getByText(/still being created/)).toBeInTheDocument();
    expect(localStorage.getItem(DRAFT)).toBeNull();
    expect(where()).toBe('/c/p');
  });

  it('keeps the draft when the browser refuses to store the prompt', async () => {
    vi.spyOn(localStorage, 'setItem').mockImplementation(() => { throw new Error('quota'); });
    await openTask();
    expect(screen.getByText(/nothing was changed/)).toBeInTheDocument();
    expect(where()).toBe('/c/p');
  });
});

describe('repositoryDirectory', () => {
  it.each([
    ['no Phoenix worktree', { cwd: '/repo/.phoenix/worktrees/a/clone', worktree_path: null }, '/repo/.phoenix/worktrees/a/clone'],
    ['worktree', { cwd: '/repo/.phoenix/worktrees/a/sub', worktree_path: '/repo/.phoenix/worktrees/a' }, '/repo'],
    ['clone inside a worktree', { cwd: '/repo/.phoenix/worktrees/a/clone/.phoenix/worktrees/b', worktree_path: '/repo/.phoenix/worktrees/a/clone/.phoenix/worktrees/b' }, '/repo/.phoenix/worktrees/a/clone'],
    ['bare repository', { cwd: '/b.git/.phoenix/worktrees/a', worktree_path: '/b.git/.phoenix/worktrees/a' }, '/b.git/.phoenix/worktrees/a'],
    ['elsewhere', { cwd: '/w/sub', worktree_path: '/w' }, '/w/sub'],
  ])('%s', (_name, conversation, expected) => {
    expect(repositoryDirectory(conversation)).toBe(expected);
  });
});
