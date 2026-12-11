import { useId } from 'react';
import type { ProductCreationWorkspace } from '../generated/ProductCreationWorkspace';
import './WorkspaceChoice.css';

interface WorkspaceChoiceProps {
  workspace: ProductCreationWorkspace;
  setWorkspace: (workspace: ProductCreationWorkspace) => void;
  disabled?: boolean;
}

export const MANAGED_WORKTREE_LABEL = 'Create a managed worktree';
export const USE_THIS_CHECKOUT_LABEL = 'Use this checkout';
export const SHARED_CHECKOUT_WARNING =
  'Other tools can edit these same files. Sharing a checkout does not coordinate simultaneous writes.';

export function WorkspaceChoice({ workspace, setWorkspace, disabled = false }: WorkspaceChoiceProps) {
  const name = useId();
  return (
    <fieldset className="workspace-choice" disabled={disabled}>
      <legend className="settings-field-label">Workspace</legend>
      <label className="workspace-choice__option">
        <input
          type="radio"
          name={name}
          checked={workspace === 'managed_worktree'}
          onChange={() => setWorkspace('managed_worktree')}
        />
        <span>
          <span className="workspace-choice__label">{MANAGED_WORKTREE_LABEL}</span>
          <span className="settings-section__hint">Phoenix works in its own worktree and leaves this checkout alone.</span>
        </span>
      </label>
      <label className="workspace-choice__option">
        <input
          type="radio"
          name={name}
          checked={workspace === 'use_this_checkout'}
          onChange={() => setWorkspace('use_this_checkout')}
        />
        <span>
          <span className="workspace-choice__label">{USE_THIS_CHECKOUT_LABEL}</span>
          <span className="settings-section__hint">
            Works in this directory on its current branch with its existing changes. Phoenix creates no worktree and never removes or resets your files.
          </span>
          <span className="settings-section__hint settings-section__hint--warning" role="note">
            {SHARED_CHECKOUT_WARNING}
          </span>
        </span>
      </label>
    </fieldset>
  );
}
