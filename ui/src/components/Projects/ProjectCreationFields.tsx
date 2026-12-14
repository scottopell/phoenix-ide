import { WorkspaceChoice } from '../WorkspaceChoice';
import { DEFAULT_PROJECT_WORKSPACE, selectedProject, type ProjectCreationOption, type ProjectCreationSelection } from './projectCreationIntent';

interface ProjectCreationFieldsProps {
  projects: readonly ProjectCreationOption[];
  selection: ProjectCreationSelection | null;
  onChange: (selection: ProjectCreationSelection | null) => void;
  disabled?: boolean;
  error?: string;
}

export function ProjectCreationFields({ projects, selection, onChange, disabled = false, error }: ProjectCreationFieldsProps) {
  const project = selectedProject(projects, selection);
  return (
    <>
      <label className="settings-field">
        <span className="settings-field-label">Project</span>
        <select className="settings-select" value={project?.id ?? ''} disabled={disabled} onChange={event => {
          const projectId = event.target.value;
          onChange(projectId ? { projectId } : null);
        }}>
          <option value="">Select a Project</option>
          {projects.filter(option => !option.archived).map(option => (
            <option key={option.id} value={option.id}>{option.name}</option>
          ))}
        </select>
      </label>
      {selection && !project && <p role="status">The selected Project is no longer available for creation.</p>}
      {project?.rootKind === 'unknown' && <p role="status">Workspace options are not available until the Project roots are classified.</p>}
      {project?.rootKind === 'has_git' && (
        <>
          <p className="settings-section__hint">This choice applies to every Git root. Non-Git directories are always shared.</p>
          <WorkspaceChoice
            workspace={selection?.workspace ?? DEFAULT_PROJECT_WORKSPACE}
            setWorkspace={workspace => onChange({ projectId: project.id, workspace })}
            disabled={disabled}
          />
        </>
      )}
      {error && <p className="new-conv-error" role="alert">{error}</p>}
    </>
  );
}
