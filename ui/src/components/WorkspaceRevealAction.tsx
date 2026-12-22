import { useEffect, useState } from 'react';
import { api, type Conversation } from '../api';

type Workspace = Pick<Conversation, 'cwd' | 'worktree_path'>;

export function WorkspaceRevealAction({ workspace, onError }: {
  workspace: Workspace;
  onError: (message: string) => void;
}) {
  const path = workspace.worktree_path ?? workspace.cwd;
  if (!/^(?:\/|[a-z]:[\\/]|\\\\)/i.test(path)) return null;
  return <RevealDirectory key={path} path={path} onError={onError} />;
}

function RevealDirectory({ path, onError }: { path: string; onError: (message: string) => void }) {
  const [available, setAvailable] = useState<AbortSignal | null>(null);
  const [pending, setPending] = useState(false);

  useEffect(() => {
    const lifetime = new AbortController();
    void (async () => {
      try {
        const info = await api.deploymentInfo();
        if (info.local_access !== true || lifetime.signal.aborted) return;
        const { valid } = await api.validateCwd(path);
        if (valid && !lifetime.signal.aborted) setAvailable(lifetime.signal);
      } catch {
        // No confirmed local directory: do not offer the host action.
      }
    })();
    return () => lifetime.abort();
  }, [path]);

  if (!available || available.aborted) return null;

  async function reveal(lifetime: AbortSignal) {
    setPending(true);
    try {
      // A missing directory would otherwise make reveal open its parent.
      const { valid } = await api.validateCwd(path);
      if (lifetime.aborted) return;
      if (!valid) {
        setAvailable(null);
        onError('The workspace directory is no longer available.');
        return;
      }
      await api.revealPath(path);
    } catch {
      if (!lifetime.aborted) onError('Could not show the workspace directory.');
    } finally {
      if (!lifetime.aborted) setPending(false);
    }
  }

  return (
    <button type="button" className="btn-secondary" disabled={pending} onClick={() => void reveal(available)}>
      {/Mac/.test(navigator.platform) ? 'Show in Finder' : 'Show in File Manager'}
    </button>
  );
}
