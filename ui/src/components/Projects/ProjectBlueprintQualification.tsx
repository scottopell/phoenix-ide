import { useEffect, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { ConfirmDialog } from '../ConfirmDialog';
import {
  archiveProjectBlueprint,
  blueprintQualificationEnabled,
  listProjectBlueprints,
  listProjectMembers,
  readProjectBlueprint,
  replaceProjectBlueprintRoots,
  requestProjectMember,
  saveProjectBlueprint,
  type ProjectMember,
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
  function selectBlueprint(id: string | null) {
    setParams(current => {
      const next = new URLSearchParams(current);
      if (id === null) next.delete('project-blueprint');
      else next.set('project-blueprint', id);
      return next;
    });
  }
  return (
    <section className="new-conv-card" aria-label="Project blueprint">
      <h2>Project blueprint</h2>
      {id === null ? (
        <>
          <ActiveProjectBlueprints params={params} />
          <ProjectBlueprintForm mode={{ kind: 'create', onSaved: saved => selectBlueprint(saved.id) }} />
        </>
      ) : (
        <>
          <SavedProjectBlueprint key={id} id={id} onArchived={() => selectBlueprint(null)} />
          <button className="btn-secondary" type="button" onClick={() => selectBlueprint(null)}>New Project blueprint</button>
        </>
      )}
    </section>
  );
}

function ActiveProjectBlueprints({ params }: { params: URLSearchParams }) {
  const [result, setResult] = useState<{ kind: 'loading' } | { kind: 'loaded'; projects: ProjectBlueprint[] } | { kind: 'error'; message: string }>({ kind: 'loading' });
  useEffect(() => {
    const controller = new AbortController();
    void listProjectBlueprints(controller.signal).then(({ projects }) => {
      if (!controller.signal.aborted) setResult({ kind: 'loaded', projects });
    }).catch(error => {
      if (!controller.signal.aborted) setResult({ kind: 'error', message: error instanceof Error ? error.message : 'Unable to list Project blueprints.' });
    });
    return () => controller.abort();
  }, []);
  if (result.kind === 'loading') return <p role="status">Loading active Project blueprints…</p>;
  if (result.kind === 'error') return <p role="alert" className="new-conv-error">{result.message}</p>;
  if (result.projects.length === 0) return <p>No active Project blueprints.</p>;
  return (
    <ul aria-label="Active Project blueprints">
      {result.projects.map(project => {
        const query = new URLSearchParams(params);
        query.set('project-blueprint', project.id);
        return <li key={project.id}><Link to={{ search: `?${query}` }}>{project.name}</Link></li>;
      })}
    </ul>
  );
}

type BlueprintFormMode =
  | { kind: 'create'; onSaved: (saved: ProjectBlueprint) => void }
  | { kind: 'replace'; blueprint: ProjectBlueprint; onSaved: (saved: ProjectBlueprint) => void; onCancel: () => void };

function ProjectBlueprintForm({ mode }: { mode: BlueprintFormMode }) {
  const [name, setName] = useState('');
  const [roots, setRoots] = useState<ProjectRoot[]>(() => mode.kind === 'replace' ? mode.blueprint.roots : [
    { kind: 'git_checkout', location: '' },
    { kind: 'directory', location: '' },
  ]);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const valid = (mode.kind === 'replace' || name.trim().length > 0)
    && roots.length > 0 && roots.every(root => root.location.trim().length > 0);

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
        const saved = mode.kind === 'create'
          ? await saveProjectBlueprint({ name, roots })
          : await replaceProjectBlueprintRoots(mode.blueprint.id, roots);
        mode.onSaved(saved);
      } catch (error) {
        setError(error instanceof Error ? error.message : 'Unable to save Project blueprint.');
      } finally {
        setPending(false);
      }
    }}>
      <fieldset disabled={pending}>
        <legend>Ordered roots</legend>
        {mode.kind === 'create' && (
          <label className="settings-field">
            <span className="settings-field-label">Project name</span>
            <input className="settings-input" required value={name} onChange={event => setName(event.target.value)} />
          </label>
        )}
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
        <button type="submit" className="btn-primary" disabled={!valid}>
          {mode.kind === 'create' ? 'Save Project blueprint' : 'Save blueprint changes'}
        </button>
        {mode.kind === 'replace' && <button type="button" className="btn-secondary" onClick={mode.onCancel}>Cancel edit</button>}
      </fieldset>
    </form>
  );
}

function ProjectMemberRequests({ projectId }: { projectId: string }) {
  const [result, setResult] = useState<{ kind: 'loading' } | { kind: 'loaded'; members: ProjectMember[] } | { kind: 'error'; message: string }>({ kind: 'loading' });
  const [submission, setSubmission] = useState<{ kind: 'idle' } | { kind: 'submitting'; requestId: string } | { kind: 'error'; requestId: string; message: string }>({ kind: 'idle' });
  useEffect(() => {
    const controller = new AbortController();
    void listProjectMembers(projectId, controller.signal).then(({ members }) => {
      if (!controller.signal.aborted) setResult({ kind: 'loaded', members });
    }).catch(error => {
      if (!controller.signal.aborted) setResult({ kind: 'error', message: error instanceof Error ? error.message : 'Unable to read Project member requests.' });
    });
    return () => controller.abort();
  }, [projectId]);

  async function submit() {
    if (result.kind !== 'loaded' || submission.kind === 'submitting') return;
    const requestId = submission.kind === 'error' ? submission.requestId : crypto.randomUUID();
    setSubmission({ kind: 'submitting', requestId });
    try {
      const accepted = await requestProjectMember(projectId, requestId);
      setResult({ kind: 'loaded', members: [...result.members.filter(member => member.id !== accepted.id), accepted] });
      setSubmission({ kind: 'idle' });
    } catch (error) {
      setSubmission({ kind: 'error', requestId, message: error instanceof Error ? error.message : 'Unable to request a Project member.' });
    }
  }

  return (
    <section aria-label="Project member requests">
      <h4>Project member requests</h4>
      <button type="button" className="btn-secondary" disabled={result.kind !== 'loaded' || submission.kind === 'submitting'} onClick={() => void submit()}>
        Request Project member
      </button>
      {result.kind === 'loading' && <p role="status">Loading Project member requests…</p>}
      {submission.kind === 'submitting' && <p role="status">Submitting Project member request…</p>}
      {result.kind === 'error' && <p role="alert" className="new-conv-error">{result.message}</p>}
      {submission.kind === 'error' && <p role="alert" className="new-conv-error">{submission.message}</p>}
      {result.kind === 'loaded' && result.members.length > 0 && (
        <ul aria-label="Accepted Project member requests">
          {result.members.map(member => (
            <li key={member.id} data-member-id={member.id}>
              {member.status === 'published' && member.slug ? (
                <Link to={`/c/${encodeURIComponent(member.slug)}`}>Open Project member conversation</Link>
              ) : (
                <p role="status">Pending — conversation not available yet</p>
              )}
              <ol aria-label="Captured workspace roots">
                {member.roots.map(root => (
                  <li key={root.location}>
                    {root.kind === 'managed_git' ? 'Managed Git' : 'Shared folder'}: <code>{root.location}</code>
                  </li>
                ))}
              </ol>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function SavedProjectBlueprint({ id, onArchived }: { id: string; onArchived: () => void }) {
  const [archive, setArchive] = useState<{ kind: 'confirm' | 'pending' } | { kind: 'error'; message: string } | null>(null);
  const [editing, setEditing] = useState(false);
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
  async function confirmArchive() {
    if (archive?.kind === 'pending') return;
    setArchive({ kind: 'pending' });
    try {
      await archiveProjectBlueprint(id);
      onArchived();
    } catch (error) {
      setArchive({ kind: 'error', message: error instanceof Error ? error.message : 'Unable to archive Project blueprint.' });
    }
  }
  return (
    <div data-project-id={blueprint.id}>
      <h3>{blueprint.name}</h3>
      {editing ? (
        <ProjectBlueprintForm mode={{
          kind: 'replace',
          blueprint,
          onSaved: updated => {
            setResult({ kind: 'saved', blueprint: updated });
            setEditing(false);
          },
          onCancel: () => setEditing(false),
        }} />
      ) : (
        <>
          <ol aria-label="Saved roots">
            {blueprint.roots.map(root => (
              <li key={root.location}>
                {root.kind === 'git_checkout' ? 'Git checkout' : 'Shared folder'}: <code>{root.location}</code>
              </li>
            ))}
          </ol>
          <button type="button" className="btn-secondary" onClick={() => setEditing(true)}>Edit Project blueprint</button>
          <ProjectMemberRequests projectId={id} />
          <button type="button" className="btn-secondary" onClick={() => setArchive({ kind: 'confirm' })}>Archive Project blueprint</button>
          {archive && <ConfirmDialog
            visible
            title={`Archive ${blueprint.name}?`}
            message="This removes the Project from the active list without deleting its saved blueprint."
            confirmText="Archive Project blueprint"
            submitting={archive.kind === 'pending'}
            {...(archive.kind === 'error' ? { error: archive.message } : {})}
            onCancel={() => setArchive(null)}
            onConfirm={() => void confirmArchive()}
          />}
        </>
      )}
    </div>
  );
}
