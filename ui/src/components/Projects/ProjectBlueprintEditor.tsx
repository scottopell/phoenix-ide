import { useRef, useState } from 'react';
import './ProjectBlueprintEditor.css';

interface ProjectBlueprintEditorProps {
  projectId: string;
  initialRoots: readonly string[];
  onSave: (projectId: string, configuredRoots: readonly string[]) => void;
  pending?: boolean;
  error?: string;
}

export function ProjectBlueprintEditor(props: ProjectBlueprintEditorProps) {
  return <BlueprintDraft key={props.projectId} {...props} />;
}

function BlueprintDraft({ projectId, initialRoots, onSave, pending, error }: ProjectBlueprintEditorProps) {
  const [roots, setRoots] = useState(() => initialRoots.map((path, id) => ({ id, path })));
  const nextId = useRef(initialRoots.length);
  const valid = roots.length > 0 && roots.every(root => root.path.trim().length > 0);

  function move(index: number, by: -1 | 1) {
    setRoots(current => {
      const from = current[index];
      const to = current[index + by];
      if (!from || !to) return current;
      const ordered = [...current];
      ordered[index] = to;
      ordered[index + by] = from;
      return ordered;
    });
  }

  return (
    <form onSubmit={event => {
      event.preventDefault();
      if (valid && !pending) onSave(projectId, roots.map(root => root.path));
    }}>
      <fieldset className="project-blueprint" disabled={pending}>
        <legend className="settings-field-label">Blueprint roots</legend>
        <p className="settings-section__hint">Changes apply to future conversations only. Add at least one directory.</p>
        <ol>
          {roots.map(({ id, path }, index) => (
            <li key={id}>
              <label className="settings-field">
                <span className="settings-field-label">Root {index + 1} path</span>
                <input className="settings-input" type="text" value={path} required onChange={event => {
                  const path = event.target.value;
                  setRoots(current => current.map(root => root.id === id ? { id, path } : root));
                }} />
              </label>
              <div className="project-blueprint__actions">
                <button className="btn-secondary" type="button" aria-label={`Move root ${index + 1} up`} disabled={index === 0} onClick={() => move(index, -1)}>↑</button>
                <button className="btn-secondary" type="button" aria-label={`Move root ${index + 1} down`} disabled={index === roots.length - 1} onClick={() => move(index, 1)}>↓</button>
                <button className="btn-secondary" type="button" aria-label={`Remove root ${index + 1}`} onClick={() => setRoots(current => current.filter(root => root.id !== id))}>Remove</button>
              </div>
            </li>
          ))}
        </ol>
        {error && <p className="new-conv-error" role="alert">{error}</p>}
        <div className="project-blueprint__actions">
          <button className="btn-secondary" type="button" onClick={() => {
            const id = nextId.current++;
            setRoots(current => [...current, { id, path: '' }]);
          }}>Add root</button>
          <button className="btn-primary" type="submit" disabled={!valid}>Save blueprint</button>
        </div>
      </fieldset>
    </form>
  );
}
