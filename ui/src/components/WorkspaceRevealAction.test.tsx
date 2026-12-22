import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { WorkspaceRevealAction } from './WorkspaceRevealAction';

const { api } = vi.hoisted(() => ({
  api: { deploymentInfo: vi.fn(), validateCwd: vi.fn(), revealPath: vi.fn() },
}));
vi.mock('../api', () => ({ api }));

const name = /show in (finder|file manager)/i;
const managed = { cwd: '/authoritative/source checkout', worktree_path: '/separately/located worktree' };
const direct = { cwd: '/existing/direct checkout', worktree_path: null };

describe('WorkspaceRevealAction', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    api.deploymentInfo.mockResolvedValue({ local_access: true });
    api.validateCwd.mockResolvedValue({ valid: true, is_git: true });
    api.revealPath.mockResolvedValue(undefined);
  });

  it.each([managed, direct])('reveals the authoritative directory only on activation (%j)', async workspace => {
    const path = workspace.worktree_path ?? workspace.cwd;
    render(<WorkspaceRevealAction workspace={workspace} onError={vi.fn()} />);
    const button = await screen.findByRole('button', { name });
    expect(api.validateCwd).toHaveBeenCalledExactlyOnceWith(path);
    expect(api.revealPath).not.toHaveBeenCalled();

    fireEvent.click(button);
    await waitFor(() => expect(api.revealPath).toHaveBeenCalledExactlyOnceWith(path));
  });

  it('does not even probe the directory before local access is confirmed', async () => {
    api.deploymentInfo.mockResolvedValue({ local_access: false });
    await act(async () => {
      render(<WorkspaceRevealAction workspace={managed} onError={vi.fn()} />);
    });
    expect(api.deploymentInfo).toHaveBeenCalledOnce();
    expect(api.validateCwd).not.toHaveBeenCalled();
    expect(screen.queryByRole('button', { name })).not.toBeInTheDocument();
    expect(api.revealPath).not.toHaveBeenCalled();
  });

  it.each(['', 'relative/checkout'])('does not offer an action for an absent or relative directory (%j)', cwd => {
    render(<WorkspaceRevealAction workspace={{ cwd }} onError={vi.fn()} />);
    expect(api.deploymentInfo).not.toHaveBeenCalled();
    expect(screen.queryByRole('button', { name })).not.toBeInTheDocument();
    expect(api.revealPath).not.toHaveBeenCalled();
  });

  it('hides a missing worktree without falling back to its source checkout', async () => {
    api.validateCwd.mockResolvedValue({ valid: false, is_git: false });
    await act(async () => {
      render(<WorkspaceRevealAction workspace={managed} onError={vi.fn()} />);
    });
    expect(api.validateCwd).toHaveBeenCalledExactlyOnceWith(managed.worktree_path);
    expect(screen.queryByRole('button', { name })).not.toBeInTheDocument();
    expect(api.revealPath).not.toHaveBeenCalled();
  });

  it('does not reveal the old path when the workspace changes during activation', async () => {
    let confirmOldPath!: (result: { valid: boolean }) => void;
    const oldPathCheck = new Promise<{ valid: boolean }>(resolve => { confirmOldPath = resolve; });
    const onError = vi.fn();
    const { rerender } = render(<WorkspaceRevealAction workspace={managed} onError={onError} />);
    const button = await screen.findByRole('button', { name });
    api.validateCwd.mockReturnValueOnce(oldPathCheck);
    fireEvent.click(button);
    expect(api.validateCwd).toHaveBeenCalledTimes(2);

    rerender(<WorkspaceRevealAction workspace={direct} onError={onError} />);
    await screen.findByRole('button', { name });
    await act(async () => { confirmOldPath({ valid: true }); });
    expect(api.revealPath).not.toHaveBeenCalled();
  });

  it('does not reveal a parent if the workspace disappeared before activation', async () => {
    api.validateCwd.mockResolvedValueOnce({ valid: true }).mockResolvedValueOnce({ valid: false });
    const onError = vi.fn();
    render(<WorkspaceRevealAction workspace={managed} onError={onError} />);
    fireEvent.click(await screen.findByRole('button', { name }));
    await waitFor(() => expect(onError).toHaveBeenCalledWith('The workspace directory is no longer available.'));
    expect(screen.queryByRole('button', { name })).not.toBeInTheDocument();
    expect(api.revealPath).not.toHaveBeenCalled();
  });
});
