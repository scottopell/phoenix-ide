import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { ConversationSettings } from './ConversationSettings';
import { SHARED_CHECKOUT_WARNING, WorkspaceChoice } from './WorkspaceChoice';

vi.mock('./SettingsFields', () => ({ SettingsFields: ({ projectDirectory, hideModelSettings }: { projectDirectory?: boolean; hideModelSettings?: boolean }) => <div data-testid="settings-fields" data-project-directory={String(!!projectDirectory)} data-hide-model-settings={String(!!hideModelSettings)} /> }));
vi.mock('./LlmStatusBanner', () => ({ LlmStatusBanner: () => null }));

afterEach(() => { cleanup(); });

describe('WorkspaceChoice', () => {
  it('names both choices, defaults to the managed worktree, and warns about sharing', () => {
    const setWorkspace = vi.fn();
    render(<WorkspaceChoice workspace="managed_worktree" setWorkspace={setWorkspace} />);
    expect(screen.getByRole('radio', { name: /Create a managed worktree/ })).toBeChecked();
    const shared = screen.getByRole('radio', { name: /Use this checkout/ });
    expect(shared).not.toBeChecked();
    expect(screen.getByRole('note')).toHaveTextContent(SHARED_CHECKOUT_WARNING);
    expect(SHARED_CHECKOUT_WARNING).toBe(
      'Other tools can edit these same files. Sharing a checkout does not coordinate simultaneous writes.',
    );
    fireEvent.click(shared);
    expect(setWorkspace).toHaveBeenCalledWith('use_this_checkout');
  });

  it('reflects a shared selection and can switch back', () => {
    const setWorkspace = vi.fn();
    render(<WorkspaceChoice workspace="use_this_checkout" setWorkspace={setWorkspace} />);
    expect(screen.getByRole('radio', { name: /Use this checkout/ })).toBeChecked();
    fireEvent.click(screen.getByRole('radio', { name: /Create a managed worktree/ }));
    expect(setWorkspace).toHaveBeenCalledWith('managed_worktree');
  });

  it('disables the group while a request is in flight', () => {
    render(<WorkspaceChoice workspace="managed_worktree" setWorkspace={vi.fn()} disabled />);
    expect(screen.getByRole('radio', { name: /Use this checkout/ })).toBeDisabled();
  });
});

describe('Project workspace choice', () => {
  it('defaults to managed and makes sharing and existing changes explicit for every Git member', () => {
    const setWorkspace = vi.fn();
    render(<WorkspaceChoice workspace="managed_worktree" setWorkspace={setWorkspace} project paths={['/repo/one', '/repo/two']} />);
    expect(screen.getByRole('radio', { name: /create managed worktrees/i })).toBeChecked();
    expect(screen.getByText('/repo/one')).toBeInTheDocument();
    expect(screen.getByText('/repo/two')).toBeInTheDocument();
    expect(screen.getByText(/all Git members use the existing checkouts/i)).toHaveTextContent(/existing|changes/i);
    expect(screen.getByText(/all Git members use the existing checkouts/i)).toHaveTextContent(/shared, not isolated/i);
    fireEvent.click(screen.getByRole('radio', { name: /use these checkouts/i }));
    expect(setWorkspace).toHaveBeenCalledWith('use_this_checkout');
  });
});

describe('ConversationSettings workspace choice', () => {
  const props = {
    languages: [], selectedLanguage: 'phoenix-native', setSelectedLanguage: vi.fn(), languageError: null, languageDisabled: false,
    cwd: '/repo', setCwd: vi.fn(), dirStatus: 'exists' as const, onDirStatusChange: vi.fn(),
    selectedModel: null, setSelectedModel: vi.fn(), selectedEffort: null, setSelectedEffort: vi.fn(),
    models: null, showAllModels: false, setShowAllModels: vi.fn(), setWorkspace: vi.fn(),
  };

  it.each([true, false])('passes the Project directory state to shared settings (project=%s)', projectWorkspace => {
    render(<ConversationSettings {...props} projectWorkspace={projectWorkspace} />);
    expect(screen.getByTestId('settings-fields')).toHaveAttribute('data-project-directory', String(projectWorkspace));
  });

  it('shows saved intent instead of editable model and language settings, then restores ordinary controls', () => {
    const request = { request_id: 'saved', cwd: '/repo', objective: 'Saved', model: 'saved-model', access_plan: 'saved-plan', effort: 'high' as const, llm_language: 'saved-language' };
    const view = render(<ConversationSettings {...props} isGitDir savedSubmissionReadOnly savedRequest={request} />);
    expect(screen.getByTestId('settings-fields')).toHaveAttribute('data-hide-model-settings', 'true');
    expect(screen.getByLabelText('Saved submission settings')).toHaveTextContent('Model: saved-model');
    expect(screen.getByLabelText('Saved submission settings')).toHaveTextContent('Access plan: saved-plan');
    expect(screen.getByLabelText('Saved submission settings')).toHaveTextContent('Effort: high');
    expect(screen.getByLabelText('Saved submission settings')).toHaveTextContent('Language: saved-language');
    expect(screen.queryByLabelText('Language')).not.toBeInTheDocument();
    expect(screen.getAllByRole('radio')).toHaveLength(2);
    view.rerender(<ConversationSettings {...props} savedSubmissionReadOnly savedRequest={{ request_id: 'saved', cwd: '/repo', objective: 'Saved', model: 'saved-model' }} />);
    expect(screen.getByLabelText('Saved submission settings')).toHaveTextContent('Access plan: Model default (omitted)');
    expect(screen.getByLabelText('Saved submission settings')).toHaveTextContent('Effort: Model default');
    expect(screen.getByLabelText('Saved submission settings')).toHaveTextContent('Language: Default (omitted)');
    view.rerender(<ConversationSettings {...props} />);
    expect(screen.getByTestId('settings-fields')).toHaveAttribute('data-hide-model-settings', 'false');
    expect(screen.getByLabelText('Language')).toBeInTheDocument();
  });

  it.each([[true, 1], [false, 0], [null, 0]])('offers the choice only for a known Git directory (isGitDir=%s)', (isGitDir, count) => {
    render(<ConversationSettings {...props} isGitDir={isGitDir} />);
    expect(screen.queryAllByRole('radio')).toHaveLength(count * 2);
  });
});
