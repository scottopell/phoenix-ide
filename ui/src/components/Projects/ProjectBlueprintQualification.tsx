import { useEffect, useState } from 'react';
import { useSearchParams } from 'react-router-dom';
import {
  blueprintQualificationEnabled,
  readProjectBlueprint,
  saveProjectBlueprint,
  type ProjectBlueprint,
  type ProjectRoot,
} from './projectBlueprintQualificationApi';

export function ProjectBlueprintQualification() {
  const [params] = useSearchParams();
  return params.get('qualify-project-blueprint') === '1' ? <ProjectBlueprintCapability /> : null;
}

function ProjectBlueprintCapability() {
  const [enabled, setEnabled] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    void blueprintQualificationEnabled(controller.signal).then(value => {
      if (!controller.signal.aborted) setEnabled(value);
    }).catch(() => { /* Without the test-server capability this panel stays unmounted. */ });
    return () => controller.abort();
  }, []);
  return enabled ? <ProjectBlueprintPanel /> : null;
}

function ProjectBlueprintPanel() {
  const [params, setParams] = useSearchParams();
  const id = params.get('project-blueprint');
  return (
    <section className="new-conv-card" aria-label="Project blueprint">
      <h2>Project blueprint</h2>
      {id === null ? (
        <ProjectBlueprintForm onSaved={savedId => setParams(current => {
          const next = new URLSearchParams(current);
          next.set('project-blueprint', savedId);
          return next;
        })} />
      ) : (
        <>
          <SavedProjectBlueprint key={id} id={id} />
          <button className="btn-secondary" type="button" onClick={() => setParams(current => {
            const next = new URLSearchParams(current);
            next.delete('project-blueprint');
            return next;
          })}>New Project blueprint</button>
        </>
      )}
    </section>
  );
}

function ProjectBlueprintForm({ onSaved }: { onSaved: (id: string) => void }) {
  const [name, setName] = useState('');
  const [roots, setRoots] = useState<ProjectRoot[]>([
    { kind: 'git_checkout', location: '' },
    { kind: 'directory', location: '' },
  ]);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const valid = name.trim().length > 0 && roots.every(root => root.location.trim().length > 0);

  function changeRoot(index: number, change: Partial<ProjectRoot>) {
    setRoots(current => current.map((root, position) => position === index ? { ...root, ...change } : root));
  }

  return (
    <form onSubmit={async event => {
      event.preventDefault();
      if (!valid || pending) return;
      setPending(true);
      setError(null);
      try {
        const saved = await saveProjectBlueprint({ name, roots });
        onSaved(saved.id);
      } catch (error) {
        setError(error instanceof Error ? error.message : 'Unable to save Project blueprint.');
      } finally {
        setPending(false);
      }
    }}>
      <fieldset disabled={pending}>
        <legend>Ordered roots</legend>
        <label className="settings-field">
          <span className="settings-field-label">Project name</span>
          <input className="settings-input" required value={name} onChange={event => setName(event.target.value)} />
        </label>
        <ol>
          {roots.map((root, index) => (
            <li key={index}>
              <label className="settings-field">
                <span className="settings-field-label">Root {index + 1} type</span>
                <select className="settings-select" value={root.kind} onChange={event => changeRoot(index, {
                  kind: event.target.value === 'git_checkout' ? 'git_checkout' : 'directory',
                })}>
                  <option value="git_checkout">Git checkout</option>
                  <option value="directory">Shared folder</option>
                </select>
              </label>
              <label className="settings-field">
                <span className="settings-field-label">Root {index + 1} path</span>
                <input className="settings-input" required value={root.location} onChange={event => changeRoot(index, { location: event.target.value })} />
              </label>
            </li>
          ))}
        </ol>
        {error && <p role="alert" className="new-conv-error">{error}</p>}
        <button type="submit" className="btn-primary" disabled={!valid}>Save Project blueprint</button>
      </fieldset>
    </form>
  );
}

function SavedProjectBlueprint({ id }: { id: string }) {
  const [result, setResult] = useState<{ kind: 'loading' } | { kind: 'saved'; blueprint: ProjectBlueprint } | { kind: 'error'; message: string }>({ kind: 'loading' });
  useEffect(() => {
    const controller = new AbortController();
    void readProjectBlueprint(id, controller.signal).then(blueprint => {
      if (!controller.signal.aborted) setResult({ kind: 'saved', blueprint });
    }).catch(error => {
      if (!controller.signal.aborted) setResult({ kind: 'error', message: error instanceof Error ? error.message : 'Unable to read Project blueprint.' });
    });
    return () => controller.abort();
  }, [id]);
  if (result.kind === 'loading') return <p role="status">Loading Project blueprint…</p>;
  if (result.kind === 'error') return <p role="alert" className="new-conv-error">{result.message}</p>;
  const { blueprint } = result;
  return (
    <div data-project-id={blueprint.id}>
      <h3>{blueprint.name}</h3>
      <ol aria-label="Saved roots">
        {blueprint.roots.map(root => (
          <li key={root.location}>
            {root.kind === 'git_checkout' ? 'Git checkout' : 'Shared folder'}: <code>{root.location}</code>
          </li>
        ))}
      </ol>
    </div>
  );
}
