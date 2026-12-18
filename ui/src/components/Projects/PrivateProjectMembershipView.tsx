import { useEffect, useState } from 'react';
import { ArchivedProjectHeader } from './ProjectGroups';
import { privateProjectsEnabled, readPrivateProjectMembership, type PrivateProjectMembership } from './privateProjectsApi';

export function PrivateProjectMembershipView({ productConversationId }: { productConversationId: string }) {
  const [membership, setMembership] = useState<PrivateProjectMembership | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      if (!await privateProjectsEnabled(controller.signal)) return;
      try {
        const value = await readPrivateProjectMembership(productConversationId, controller.signal);
        if (!controller.signal.aborted) setMembership(value);
      } catch (error) {
        if (!controller.signal.aborted) setError(error instanceof Error ? error.message : 'Unable to read Project membership.');
      }
    })().catch(() => { /* No capability: leave the ordinary conversation unchanged. */ });
    return () => controller.abort();
  }, [productConversationId]);
  if (error) return <p role="alert">{error}</p>;
  if (!membership) return null;
  return (
    <section
      aria-label="Project membership"
      data-project-id={membership.project_id}
      data-product-conversation-id={productConversationId}
    >
      {membership.archived ? (
        <ArchivedProjectHeader context={{ kind: 'open_member', project: {
          id: membership.project_id, name: membership.name, archived: membership.archived,
        } }} />
      ) : <p>Project: <strong>{membership.name}</strong></p>}
      <p>Workspace: <code data-testid="project-workspace-cwd">{membership.cwd}</code></p>
      <ol aria-label="Workspace roots">
        {membership.roots.map(root => (
          <li key={root.location}>
            <span data-testid="project-root-kind">{root.kind === 'git_checkout' ? 'Managed worktree' : 'Shared directory'}</span>{' '}
            <code data-testid="project-configured-root">{root.location}</code>{' → '}
            <code data-testid="project-exposed-root">{root.exposure_path}</code>
          </li>
        ))}
      </ol>
    </section>
  );
}
