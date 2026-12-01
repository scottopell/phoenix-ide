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
const validateCwd = vi.hoisted(() => vi.fn());
vi.mock('../api', () => ({ api: { validateCwd } }));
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
  validateCwd.mockReset().mockResolvedValue({ valid: true, is_git: true });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

describe('Start working', () => {
  it('prefills New with the prompt and the repository directory, and sends nothing', async () => {
    await openTask();
    await waitFor(() => expect(where()).toBe('/new'));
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
    await waitFor(() => expect(where()).toBe('/new'));
    expect(localStorage.getItem(DRAFT)).toContain('Do the thing');
  });

  it('does not touch the draft while a creation from New is unfinished', async () => {
    active.id = 'request';
    await openTask();
    expect(screen.getByText(/still being created/)).toBeInTheDocument();
    expect(localStorage.getItem(DRAFT)).toBeNull();
    expect(where()).toBe('/c/p');
  });

  it('keeps the draft when the browser refuses to store the prompt', async () => {
    const original = localStorage.setItem;
    localStorage.setItem = () => { throw new Error('quota'); };
    await openTask();
    expect(await screen.findByText(/nothing was changed/)).toBeInTheDocument();
    localStorage.setItem = original;
    expect(where()).toBe('/c/p');
  });

  it('asks again when another tab writes a draft while the directory is checked', async () => {
    let answer!: (value: unknown) => void;
    validateCwd.mockReturnValue(new Promise((resolve) => { answer = resolve; }));
    await openTask();
    localStorage.setItem(DRAFT, 'written elsewhere');
    answer({ valid: true, is_git: true });
    expect(await screen.findByRole('button', { name: 'Replace draft' })).toBeInTheDocument();
    expect(localStorage.getItem(DRAFT)).toBe('written elsewhere');
    expect(where()).toBe('/c/p');
  });
});

describe('repositoryDirectory', () => {
  const inWorktree = { cwd: '/repo/.phoenix/worktrees/a/sub', worktree_path: '/repo/.phoenix/worktrees/a' };
  it.each([
    ['usable checkout', inWorktree, { valid: true, is_git: true }, '/repo'],
    ['bare repository', inWorktree, { valid: true, is_git: false }, inWorktree.cwd],
    ['missing directory', inWorktree, { valid: false, is_git: false }, inWorktree.cwd],
    ['clone inside a worktree', { cwd: '/r/.phoenix/worktrees/a/c/.phoenix/worktrees/b', worktree_path: '/r/.phoenix/worktrees/a/c/.phoenix/worktrees/b' }, { valid: true, is_git: true }, '/r/.phoenix/worktrees/a/c'],
    ['no worktree', { cwd: '/home/me', worktree_path: null }, { valid: true, is_git: true }, '/home/me'],
  ])('%s', async (_name, conversation, answer, expected) => {
    expect(await repositoryDirectory(conversation, async () => answer)).toBe(expected);
  });

  it('keeps the own directory when the server cannot answer', async () => {
    expect(await repositoryDirectory(inWorktree, async () => { throw new Error('offline'); })).toBe(inWorktree.cwd);
  });
});
