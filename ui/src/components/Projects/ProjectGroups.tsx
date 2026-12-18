import { useId, useState, type ReactNode } from 'react';
import { ConfirmDialog } from '../ConfirmDialog';

export interface ProjectSummary {
  id: string;
  name: string;
  archived: boolean;
}

interface ProjectGroup extends ProjectSummary {
  members: readonly { id: string; content: ReactNode }[];
}

interface ProjectGroupsProps {
  projects: readonly ProjectGroup[];
  onArchive: (projectId: string) => void;
  archiveFeedback?:
    | { projectId: string; kind: 'pending' }
    | { projectId: string; kind: 'error'; message: string };
}

export function ProjectGroups({ projects, onArchive, archiveFeedback }: ProjectGroupsProps) {
  const [archiveId, setArchiveId] = useState<string | null>(null);
  const active = projects.filter(project => !project.archived);
  const target = active.find(project => project.id === archiveId);
  const feedback = archiveFeedback?.projectId === target?.id ? archiveFeedback : undefined;
  return (
    <>
      {active.map(project => (
        <ProjectGroupSection key={project.id} project={project} onArchive={() => setArchiveId(project.id)} />
      ))}
      {target && (
        <ConfirmDialog
          visible
          title={`Archive ${target.name}?`}
          message="New conversations can no longer be created in this Project. Existing conversations stay as they are."
          confirmText="Archive Project"
          submitting={feedback?.kind === 'pending'}
          {...(feedback?.kind === 'error' ? { error: feedback.message } : {})}
          onConfirm={() => onArchive(target.id)}
          onCancel={() => setArchiveId(null)}
        />
      )}
    </>
  );
}

function ProjectGroupSection({ project, onArchive }: { project: ProjectGroup; onArchive: () => void }) {
  const heading = useId();
  return (
    <section aria-labelledby={heading} data-project-id={project.id}>
      <h3 id={heading}>{project.name}</h3>
      <ul>{project.members.map(member => <li key={member.id}>{member.content}</li>)}</ul>
      <button type="button" className="btn-secondary" onClick={onArchive}>Archive Project</button>
    </section>
  );
}

export function ArchivedProjectHeader({ context }: {
  context: { kind: 'open_member'; project: ProjectSummary } | { kind: 'other' };
}) {
  if (context.kind !== 'open_member' || !context.project.archived) return null;
  return <header>{context.project.name} <span>(archived Project)</span></header>;
}
