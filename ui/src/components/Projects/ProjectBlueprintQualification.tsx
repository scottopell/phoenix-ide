import { useEffect, useRef, useState, type MutableRefObject } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { ConfirmDialog } from '../ConfirmDialog';
import {
  archiveProjectBlueprint,
  ProjectMemberRejection,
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
  type ProjectWorkspace,
} from './projectBlueprintQualificationApi';

export function ProjectBlueprintQualification() {
  const [params] = useSearchParams();
  return params.get('qualify-project-blueprint') === '1' ? <ProjectBlueprintCapability /> : null;
}

function ProjectBlueprintCapability() {
  const [capability, setCapability] = useState({ enabled: false, direct: false });
  useEffect(() => {
    const controller = new AbortController();
    void blueprintQualificationEnabled(controller.signal).then(value => {
      if (!controller.signal.aborted) setCapability(value);
    }).catch(() => { /* Without the test-server capability this panel stays unmounted. */ });
    return () => controller.abort();
  }, []);
  return capability.enabled ? <ProjectBlueprintPanel direct={capability.direct} /> : null;
}

function ProjectBlueprintPanel({ direct }: { direct: boolean }) {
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
          <SavedProjectBlueprint key={id} id={id} direct={direct} onArchived={() => selectBlueprint(null)} />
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

type MemberAttempt = { projectId: string; requestId: string; workspace: ProjectWorkspace; objective?: string };
type MemberSubmission =
  | { kind: 'idle' }
  | { kind: 'submitting'; attempt: MemberAttempt }
  | { kind: 'uncertain'; attempt: MemberAttempt; message: string }
  | { kind: 'rejected'; message: string }
  | { kind: 'storage-error' };

function memberAttemptKey(projectId: string) {
  return `project-qualification-member-attempt:${projectId}`;
}

function loadMemberAttempt(projectId: string): MemberSubmission {
  try {
    const stored = sessionStorage.getItem(memberAttemptKey(projectId));
    if (stored === null) return { kind: 'idle' };
    const attempt = JSON.parse(stored) as Partial<MemberAttempt> | null;
    if (!attempt || attempt.projectId !== projectId || typeof attempt.requestId !== 'string'
      || !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(attempt.requestId)
      || (attempt.workspace !== 'managed_worktree' && attempt.workspace !== 'use_this_checkout')
      || (attempt.objective !== undefined && (typeof attempt.objective !== 'string' || !attempt.objective.trim() || attempt.workspace !== 'use_this_checkout'))) {
      return { kind: 'storage-error' };
    }
    return { kind: 'uncertain', attempt: attempt as MemberAttempt, message: 'The previous request outcome is uncertain. Retry the same request.' };
  } catch {
    return { kind: 'storage-error' };
  }
}

function sameMemberCapture(a: ProjectMember, b: ProjectMember): boolean {
  return a.id === b.id && a.requestId === b.requestId && a.workspace === b.workspace
    && a.roots.length === b.roots.length
    && a.roots.every((root, index) => {
      const other = b.roots[index];
      return other !== undefined && root.kind === other.kind && root.location === other.location;
    });
}

function preferPublished(a: ProjectMember, b: ProjectMember): ProjectMember {
  return a.status === 'published' && b.status !== 'published' ? a : b;
}

function mergeMembers(known: ProjectMember[], incoming: ProjectMember[]): ProjectMember[] {
  const merged = [...known];
  const seenIds = new Set<string>();
  const seenRequests = new Set<string>();
  for (const member of incoming) {
    if (seenIds.has(member.id) || seenRequests.has(member.requestId)) throw new Error('Inconsistent Project member inventory.');
    seenIds.add(member.id);
    seenRequests.add(member.requestId);
    const index = merged.findIndex(existing => existing.id === member.id || existing.requestId === member.requestId);
    if (index < 0) merged.push(member);
    else {
      const existing = merged[index];
      if (!existing || !sameMemberCapture(existing, member)) throw new Error('Inconsistent Project member inventory.');
      merged[index] = preferPublished(existing, member);
    }
  }
  return merged;
}

function ProjectMemberRequests({ projectId, direct, hasGit, knownMembers, recoveryOnly = false }: { projectId: string; direct: boolean; hasGit: boolean; knownMembers: MutableRefObject<ProjectMember[]>; recoveryOnly?: boolean }) {
  const [submission, setSubmission] = useState<MemberSubmission>(() => loadMemberAttempt(projectId));
  const [workspace, setWorkspace] = useState<ProjectWorkspace>(() => {
    const stored = loadMemberAttempt(projectId);
    return stored.kind === 'uncertain' ? stored.attempt.workspace : 'managed_worktree';
  });
  const [objective, setObjective] = useState(() => {
    const stored = loadMemberAttempt(projectId);
    return stored.kind === 'uncertain' ? stored.attempt.objective ?? '' : '';
  });
  const [result, setResult] = useState<{ kind: 'loading' } | { kind: 'loaded'; members: ProjectMember[] } | { kind: 'error'; message: string }>({ kind: 'loading' });
  const [inventoryState, setInventoryState] = useState<'complete' | 'loading' | 'incomplete'>('complete');
  const mounted = useRef(false);
  const inFlight = useRef(false);
  const listGeneration = useRef(0);
  const initialInventory = useRef<Promise<void>>(Promise.resolve());
  const recovering = useRef(submission.kind === 'uncertain');
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    const generation = ++listGeneration.current;
    let timedOut = false;
    const timeout = recovering.current ? window.setTimeout(() => { timedOut = true; controller.abort(); }, 5000) : undefined;
    initialInventory.current = listProjectMembers(projectId, controller.signal).then(({ members }) => {
      if (!controller.signal.aborted && generation === listGeneration.current) {
        const merged = mergeMembers(knownMembers.current, members);
        const complete = knownMembers.current.every(known => members.some(member => sameMemberCapture(known, member)));
        knownMembers.current = merged;
        setResult({ kind: 'loaded', members: merged });
        setInventoryState(complete ? 'complete' : 'incomplete');
      }
    }).catch(error => {
      if ((!controller.signal.aborted || timedOut) && generation === listGeneration.current) {
        setResult({ kind: 'error', message: timedOut ? 'Project member inventory timed out.' : error instanceof Error ? error.message : 'Unable to read Project member requests.' });
      }
    }).finally(() => { if (timeout !== undefined) window.clearTimeout(timeout); });
    return () => { if (timeout !== undefined) window.clearTimeout(timeout); controller.abort(); };
  }, [projectId, knownMembers]);

  async function submit() {
    if ((result.kind !== 'loaded' && submission.kind !== 'uncertain') || inFlight.current || submission.kind === 'submitting' || submission.kind === 'storage-error') return;
    const retry = submission.kind === 'uncertain';
    const attempt: MemberAttempt = retry ? submission.attempt : {
      projectId, requestId: crypto.randomUUID(), workspace: direct && hasGit ? workspace : 'managed_worktree',
      ...(direct && hasGit && workspace === 'use_this_checkout' && objective.trim() ? { objective } : {}),
    };
    try {
      sessionStorage.setItem(memberAttemptKey(projectId), JSON.stringify(attempt));
    } catch {
      setSubmission({ kind: 'storage-error' });
      return;
    }
    inFlight.current = true;
    setSubmission({ kind: 'submitting', attempt });
    try {
      const accepted = await requestProjectMember(attempt.projectId, attempt.requestId, attempt.workspace, attempt.objective);
      await initialInventory.current;
      if (!mounted.current) return;
      let retained: ProjectMember[];
      try {
        retained = mergeMembers(knownMembers.current, [accepted]);
      } catch {
        throw new Error('Inconsistent Project member receipt.');
      }
      sessionStorage.removeItem(memberAttemptKey(projectId));
      const generation = ++listGeneration.current;
      knownMembers.current = retained;
      setInventoryState('loading');
      setResult({ kind: 'loaded', members: retained });
      void listProjectMembers(projectId).then(({ members }) => {
        if (mounted.current && generation === listGeneration.current) {
          const merged = mergeMembers(knownMembers.current, members);
          const complete = knownMembers.current.every(known => members.some(member => sameMemberCapture(known, member)));
          knownMembers.current = merged;
          setResult({ kind: 'loaded', members: merged });
          setInventoryState(complete ? 'complete' : 'incomplete');
        }
      }).catch(() => { /* The receipt remains available without the inventory. */ });
      setWorkspace('managed_worktree');
      setObjective('');
      setSubmission({ kind: 'idle' });
    } catch (error) {
      await initialInventory.current;
      if (!mounted.current) return;
      if (error instanceof ProjectMemberRejection && knownMembers.current.some(member => member.requestId === attempt.requestId)) {
        setSubmission({ kind: 'uncertain', attempt, message: 'Inconsistent Project member rejection. The outcome is uncertain; retry the same request.' });
      } else if (error instanceof ProjectMemberRejection) {
        try {
          sessionStorage.removeItem(memberAttemptKey(projectId));
          setWorkspace('managed_worktree');
          setSubmission({ kind: 'rejected', message: error.message });
        } catch {
          setSubmission({ kind: 'storage-error' });
        }
      } else {
        setSubmission({ kind: 'uncertain', attempt, message: `${error instanceof Error ? error.message : 'Unable to request a Project member.'} The outcome is uncertain; retry the same request.` });
      }
    } finally {
      inFlight.current = false;
    }
  }

  return (
    <section aria-label="Project member requests">
      <h4>Project member requests</h4>
      {direct && (!recoveryOnly || submission.kind === 'uncertain' || submission.kind === 'submitting') && (hasGit || submission.kind === 'uncertain' || submission.kind === 'submitting') && (
        <fieldset role="radiogroup" disabled={submission.kind === 'submitting' || submission.kind === 'uncertain' || submission.kind === 'storage-error'}>
          <legend>Workspace for this member</legend>
          <label><input type="radio" name="project-member-workspace" checked={workspace === 'managed_worktree'} onChange={() => setWorkspace('managed_worktree')} />Managed worktree</label>
          <label><input type="radio" name="project-member-workspace" checked={workspace === 'use_this_checkout'} onChange={() => setWorkspace('use_this_checkout')} />Use this checkout</label>
          <p>Using this checkout shares changes with other writers; Phoenix does not own the checkout.</p>
        </fieldset>
      )}
      {direct && workspace === 'use_this_checkout' && ((!recoveryOnly && hasGit) || submission.kind === 'uncertain' || submission.kind === 'submitting') && <label>First objective (private qualification)
        <textarea value={objective} onChange={event => setObjective(event.target.value)} disabled={submission.kind === 'submitting' || submission.kind === 'uncertain' || submission.kind === 'storage-error'} />
      </label>}
      {(!recoveryOnly || submission.kind === 'uncertain' || submission.kind === 'submitting') && <button type="button" className="btn-secondary" disabled={(result.kind !== 'loaded' && submission.kind !== 'uncertain') || submission.kind === 'submitting' || submission.kind === 'storage-error'} onClick={() => void submit()}>
        Request Project member
      </button>}
      {result.kind === 'loading' && <p role="status">Loading Project member requests…</p>}
      {submission.kind === 'submitting' && <p role="status">Submitting Project member request…</p>}
      {result.kind === 'error' && <p role="alert" className="new-conv-error">{result.message}</p>}
      {(submission.kind === 'uncertain' || submission.kind === 'rejected') && <p role="alert" className="new-conv-error">{submission.message}</p>}
      {submission.kind === 'storage-error' && <p role="alert" className="new-conv-error">Unable to preserve the request identity in this tab. No new request can be started.</p>}
      {inventoryState !== 'complete' && <p role="status">Full member inventory is unavailable or loading; the accepted receipt is shown.{inventoryState === 'incomplete' && ' Refresh complete.'}</p>}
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
                    {root.kind === 'managed_git' ? 'Managed Git' : root.kind === 'direct_git' ? 'Direct Git' : 'Shared folder'}: <code>{root.location}</code>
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

function SavedProjectBlueprint({ id, direct, onArchived }: { id: string; direct: boolean; onArchived: () => void }) {
  const [archive, setArchive] = useState<{ kind: 'confirm' | 'pending' } | { kind: 'error'; message: string } | null>(null);
  const [editing, setEditing] = useState(false);
  const knownMembers = useRef<ProjectMember[]>([]);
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
  if (result.kind === 'error') {
    const stored = loadMemberAttempt(id);
    return <>
      <p role="alert" className="new-conv-error">{result.message}</p>
      {stored.kind !== 'idle' && <ProjectMemberRequests key={id} projectId={id} direct={direct} hasGit knownMembers={knownMembers} recoveryOnly />}
    </>;
  }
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
          <ProjectMemberRequests key={id} projectId={id} direct={direct} hasGit={blueprint.roots.some(root => root.kind === 'git_checkout')} knownMembers={knownMembers} />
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
