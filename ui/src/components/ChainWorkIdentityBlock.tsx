import type { ChainWorkIdentity, ProductConversationSnapshotView } from '../api';

type WorkIdentity = ChainWorkIdentity | NonNullable<ProductConversationSnapshotView['work_identity']>;

export function ChainWorkIdentityBlock({
  identity,
  title = 'Work identity',
}: {
  identity: WorkIdentity | null;
  title?: string | null;
}) {
  if (!identity) {
    return (
      <section className="chain-work-identity chain-work-identity--empty">
        {title && <span className="chain-work-identity-title">{title}</span>}
        <span className="chain-work-identity-empty">No managed work scope</span>
      </section>
    );
  }

  return (
    <section className="chain-work-identity">
      {title && <span className="chain-work-identity-title">{title}</span>}
      <dl className="chain-work-identity-fields">
        {identity.task_id && (
          <div className="chain-work-identity-field">
            <dt>Task</dt>
            <dd title={identity.task_title ?? identity.task_id}>
              <span className="chain-work-identity-task-id">{identity.task_id}</span>
              {identity.task_title ? ` ${identity.task_title}` : ''}
            </dd>
          </div>
        )}
        <div className="chain-work-identity-field">
          <dt>Worktree</dt>
          <dd className="chain-work-identity-path" title={identity.worktree_path}>
            {identity.worktree_path}
          </dd>
        </div>
      </dl>
    </section>
  );
}
