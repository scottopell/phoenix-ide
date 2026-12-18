import { useRef, useState, type ComponentProps } from 'react';
import { Link } from 'react-router-dom';
import { archivePrivateProject, type PrivateProject, type PrivateProjectRoot } from './privateProjectsApi';
import { ProjectGroups } from './ProjectGroups';
import { MANAGED_WORKTREE_LABEL } from '../WorkspaceChoice';
import './ProjectBlueprintEditor.css';

interface PrivateProjectFieldsProps {
  projects: readonly PrivateProject[];
  selected: PrivateProject | null;
  onSelect: (project: PrivateProject | null) => void;
  onSave: (name: string, roots: PrivateProjectRoot[]) => Promise<void>;
  onEdit: (projectId: string, roots: PrivateProjectRoot[]) => Promise<void>;
  onArchived: (projectId: string) => void;
  disabled: boolean;
}

export function PrivateProjectFields({ projects, selected, onSelect, onSave, onEdit, onArchived, disabled }: PrivateProjectFieldsProps) {
  const [form, setForm] = useState<{ kind: 'new' } | { kind: 'edit'; project: PrivateProject } | null>(null);
  const [archiveFeedback, setArchiveFeedback] = useState<NonNullable<ComponentProps<typeof ProjectGroups>['archiveFeedback']>>();
  async function archive(projectId: string) {
    if (archiveFeedback?.kind === 'pending') return;
    setArchiveFeedback({ projectId, kind: 'pending' });
    try {
      await archivePrivateProject(projectId);
      onArchived(projectId);
      setArchiveFeedback(undefined);
    } catch (error) {
      setArchiveFeedback({ projectId, kind: 'error', message: error instanceof Error ? error.message : 'Unable to archive Project.' });
    }
  }
  return (
    <section aria-label="Project creation">
      <label className="settings-field">
        <span className="settings-field-label">Project</span>
        <select
          className="settings-select"
          value={selected?.id ?? ''}
          disabled={disabled || form !== null}
          onChange={event => onSelect(projects.find(project => project.id === event.target.value) ?? null)}
        >
          <option value="">No Project (choose a directory)</option>
          {projects.map(project => <option key={project.id} value={project.id}>{project.name}</option>)}
        </select>
      </label>
      {selected && (
        <fieldset className="workspace-choice" aria-label="Workspace" disabled={disabled}>
          <label>
            <input type="radio" checked readOnly />{' '}{MANAGED_WORKTREE_LABEL}
          </label>
          <p className="settings-section__hint">Git roots use managed worktrees; other directories are shared. Direct checkout is unavailable on this test server.</p>
        </fieldset>
      )}
      {form ? (
        <PrivateProjectForm
          project={form.kind === 'edit' ? form.project : null}
          onSave={form.kind === 'edit' ? (_, roots) => onEdit(form.project.id, roots) : onSave}
          onClose={() => setForm(null)}
          disabled={disabled}
        />
      ) : (
        <div className="project-blueprint__actions">
          <button type="button" className="btn-secondary" disabled={disabled} onClick={() => setForm({ kind: 'new' })}>New Project</button>
          {selected && (
            <button type="button" className="btn-secondary" disabled={disabled} onClick={() => setForm({ kind: 'edit', project: selected })}>
              Edit Project blueprint
            </button>
          )}
        </div>
      )}
      <ProjectGroups
        projects={projects.map(project => ({
          id: project.id,
          name: project.name,
          archived: false,
          members: project.members.map(member => ({
            id: member.product_conversation_id,
            content: <Link to={`/c/${encodeURIComponent(member.product_conversation_id)}`}>{member.title}</Link>,
          })),
        }))}
        onArchive={projectId => void archive(projectId)}
        {...(archiveFeedback ? { archiveFeedback } : {})}
      />
    </section>
  );
}

function PrivateProjectForm({ project, onSave, onClose, disabled }: {
  project: PrivateProject | null;
  onSave: PrivateProjectFieldsProps['onSave'];
  onClose: () => void;
  disabled: boolean;
}) {
  const [name, setName] = useState(project?.name ?? '');
  const [roots, setRoots] = useState(() => {
    const initialRoots: PrivateProjectRoot[] = project?.roots ?? [{ kind: 'git_checkout', location: '' }];
    return initialRoots.map((root, draftId) => ({ ...root, draftId }));
  });
  const nextId = useRef(roots.length);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const saving = useRef(false);
  const valid = name.trim().length > 0 && roots.length > 0 && roots.every(root => root.location.trim().length > 0);

  return (
    <form onSubmit={async event => {
      event.preventDefault();
      if (!valid || disabled || saving.current) return;
      saving.current = true;
      setPending(true);
      setError(null);
      try {
        await onSave(name, roots.map(({ kind, location }) => ({ kind, location })));
        onClose();
      } catch (error) {
        setError(error instanceof Error ? error.message : 'Unable to save Project.');
      } finally {
        saving.current = false;
        setPending(false);
      }
    }}>
      <fieldset className="project-blueprint" disabled={pending || disabled}>
        <legend className="settings-field-label">{project ? `Edit ${project.name} blueprint` : 'New Project blueprint'}</legend>
        {project ? (
          <p>Changes apply only to future conversations. Existing and already queued conversations keep their original workspace.</p>
        ) : (
          <label className="settings-field">
            <span className="settings-field-label">Project name</span>
            <input className="settings-input" required value={name} onChange={event => setName(event.target.value)} />
          </label>
        )}
        <ol>
          {roots.map(({ draftId, kind, location }, index) => (
            <li key={draftId}>
              <label className="settings-field">
                <span className="settings-field-label">Root {index + 1} type</span>
                <select className="settings-select" value={kind} onChange={event => {
                  const kind = event.target.value === 'directory' ? 'directory' : 'git_checkout';
                  setRoots(current => current.map(root => root.draftId === draftId ? { ...root, kind } : root));
                }}>
                  <option value="git_checkout">Git checkout</option>
                  <option value="directory">Shared directory</option>
                </select>
              </label>
              <label className="settings-field">
                <span className="settings-field-label">Root {index + 1} path</span>
                <input className="settings-input" required value={location} onChange={event => {
                  const location = event.target.value;
                  setRoots(current => current.map(root => root.draftId === draftId ? { ...root, location } : root));
                }} />
              </label>
              <button type="button" className="btn-secondary" aria-label={`Remove root ${index + 1}`} onClick={() => setRoots(current => current.filter(root => root.draftId !== draftId))}>Remove</button>
            </li>
          ))}
        </ol>
        {error && <p className="new-conv-error" role="alert">{error}</p>}
        <div className="project-blueprint__actions">
          <button type="button" className="btn-secondary" onClick={() => {
            const draftId = nextId.current++;
            setRoots(current => [...current, { draftId, kind: 'directory', location: '' }]);
          }}>Add root</button>
          <button type="button" className="btn-secondary" onClick={onClose}>Cancel</button>
          <button type="submit" className="btn-primary" disabled={!valid}>{project ? 'Save blueprint' : 'Save Project'}</button>
        </div>
      </fieldset>
    </form>
  );
}
