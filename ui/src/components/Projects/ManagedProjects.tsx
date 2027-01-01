import { useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import './ManagedProjects.css';

export type ManagedProject = {
  id: string;
  name: string;
  checkout_one: string;
  checkout_two: string | null;
  shared_folder: string | null;
};

function rootNameAdvisory(project: Pick<ManagedProject, 'checkout_one' | 'checkout_two' | 'shared_folder'>): string | null {
  const seen = new Map<string, string>();
  for (const [path, label] of [
    [project.checkout_one, 'Git checkout 1'],
    [project.checkout_two, 'Git checkout 2'],
    [project.shared_folder, 'Shared folder'],
  ] as const) {
    const name = path?.split('/').findLast(part => part !== '' && part !== '.');
    if (!name || name === '..') continue;
    const other = seen.get(name);
    if (other) return `${other} and ${label} both end in “${name}”. Final directory names must be distinct after following links.`;
    seen.set(name, label);
  }
  return null;
}

function readRecipe(form: HTMLFormElement) {
  const data = new FormData(form);
  return {
    name: String(data.get('name') ?? ''), checkout_one: String(data.get('checkout_one') ?? ''),
    checkout_two: String(data.get('checkout_two') ?? '') || null,
    shared_folder: String(data.get('shared_folder') ?? '') || null,
  };
}

export function ManagedProjectRecoveryReview({ projectId, expectedRoots }: { projectId: string; expectedRoots: [string, string][] }) {
  const [result, setResult] = useState<ManagedProject | 'unavailable' | 'error' | null>(null);
  const [busy, setBusy] = useState(false);
  async function review() {
    setBusy(true);
    try {
      const response = await fetch('/api/managed-projects');
      if (!response.ok) throw new Error('Project list unavailable');
      const projects = await response.json() as ManagedProject[];
      setResult(projects.find(project => project.id === projectId) ?? 'unavailable');
    } catch {
      setResult('error');
    } finally {
      setBusy(false);
    }
  }
  const labels = ['Git checkout 1', 'Git checkout 2', 'Shared folder'];
  const current = result && typeof result === 'object' ? [result.checkout_one, result.checkout_two, result.shared_folder] : null;
  return <div>
    <button type="button" disabled={busy} onClick={() => void review()}>Review saved and current Project</button>
    {result && <div>
      {result === 'error' && <p>Current Project could not be verified. Try review again; the original request remains under observation.</p>}
      {result === 'unavailable' && <p>Current Project is archived, unavailable, or unsupported. The original request remains under observation.</p>}
      {current && <p>Current Project: {typeof result === 'object' ? result.name : ''}</p>}
      <ul>{labels.map((label, index) => (expectedRoots[index] || current?.[index]) && <li key={label}>{label}: saved {expectedRoots[index]?.[1] ?? '(absent)'}{current ? `; current ${current[index] ?? '(absent)'}` : ''}</li>)}</ul>
      <p>Restore the original saved recipe and roots before retrying the original request. A different Project cannot replace an unresolved request.</p>
    </div>}
  </div>;
}

export function ManagedProjects({ onSelect, onInvalidate }: { onSelect: (project: ManagedProject | null) => void; onInvalidate: () => void }) {
  const [projects, setProjects] = useState<ManagedProject[] | null>(null);
  const [selected, setSelected] = useState('');
  const [selectionStale, setSelectionStale] = useState(false);
  const [conflictedIds, setConflictedIds] = useState<Set<string>>(() => new Set());
  const [name, setName] = useState('');
  const [checkoutOne, setCheckoutOne] = useState('');
  const [checkoutTwo, setCheckoutTwo] = useState('');
  const [sharedFolder, setSharedFolder] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const operationPending = useRef(false);
  const mounted = useRef(false);
  const [editing, setEditing] = useState<ManagedProject | null>(null);
  const [editAdvisory, setEditAdvisory] = useState<string | null>(null);
  const [confirmArchive, setConfirmArchive] = useState<ManagedProject | null>(null);
  const [currentReview, setCurrentReview] = useState<ManagedProject | 'unavailable' | null>(null);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    void fetch('/api/managed-projects', { signal: controller.signal })
      .then(async (response) => {
        if (response.ok) setProjects(await response.json() as ManagedProject[]);
        else if (response.status !== 404) setError('Unable to load managed Projects.');
      })
      .catch(() => { if (!controller.signal.aborted) setError('Unable to load managed Projects.'); });
    return () => { mounted.current = false; controller.abort(); };
  }, []);

  if (projects === null && !error) return null;

  const selectedProject = projects?.find(project => project.id === selected);
  const selectedAdvisory = selectedProject ? rootNameAdvisory(selectedProject) : null;
  const createAdvisory = rootNameAdvisory({ checkout_one: checkoutOne, checkout_two: checkoutTwo, shared_folder: sharedFolder });

  async function save(event: FormEvent) {
    event.preventDefault();
    if (operationPending.current) return;
    const recipe = { name, checkout_one: checkoutOne, checkout_two: checkoutTwo || null, shared_folder: sharedFolder || null };
    operationPending.current = true;
    setBusy(true);
    setError('');
    try {
      const response = await fetch('/api/managed-projects', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(recipe),
      });
      if (!response.ok) throw new Error('Project could not be saved. Supply one Git checkout, or two distinct Git checkouts and a shared folder.');
      const project = await response.json() as ManagedProject;
      if (!mounted.current) return;
      setProjects((previous) => [...(previous ?? []), project]);
      setSelected(project.id); setSelectionStale(false);
      setEditing(null); setConfirmArchive(null); setCurrentReview(null);
      onSelect(project);
      setName(''); setCheckoutOne(''); setCheckoutTwo(''); setSharedFolder('');
    } catch (failure) {
      if (mounted.current) setError(failure instanceof Error ? failure.message : 'Project could not be saved.');
    } finally {
      operationPending.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  async function update(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!editing || operationPending.current) return;
    const replacement = readRecipe(event.currentTarget);
    operationPending.current = true;
    const { id, ...expected } = editing;
    setBusy(true); setError('');
    try {
      const response = await fetch(`/api/managed-projects/${encodeURIComponent(id)}`, {
        method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ expected, replacement }),
      });
      if (response.status === 409) {
        if (mounted.current) { setConflictedIds(previous => new Set(previous).add(id)); setCurrentReview(null); setSelectionStale(true); setConfirmArchive(null); onInvalidate(); }
        throw new Error('Project changed or was archived. Your draft was not saved; review the current Project before trying again.');
      }
      if (!response.ok) throw new Error('Project could not be saved. Check the name and roots.');
      const project = await response.json() as ManagedProject;
      window.dispatchEvent(new Event('managed-projects-changed'));
      if (!mounted.current) return;
      setProjects(previous => (previous ?? []).map(item => item.id === id ? project : item));
      if (!selectionStale) onSelect(project);
      setEditing(null); setCurrentReview(null); setConfirmArchive(null);
    } catch (failure) { if (mounted.current) setError(failure instanceof Error ? failure.message : 'Project could not be saved.'); }
    finally { operationPending.current = false; if (mounted.current) setBusy(false); }
  }

  async function reviewCurrent() {
    if (!editing || operationPending.current) return;
    operationPending.current = true;
    setCurrentReview(null);
    setBusy(true);
    try {
      const response = await fetch('/api/managed-projects');
      if (!response.ok) throw new Error('Unable to review the current Project.');
      const list = await response.json() as ManagedProject[];
      if (!mounted.current) return;
      const current = list.find(project => project.id === editing.id);
      setProjects(list);
      setConflictedIds(new Set());
      setCurrentReview(current ?? 'unavailable');
      if (!current || current.name !== editing.name || current.checkout_one !== editing.checkout_one || current.checkout_two !== editing.checkout_two || current.shared_folder !== editing.shared_folder) {
        setSelectionStale(true);
        setConfirmArchive(null);
        onInvalidate();
      }
    } catch (failure) { if (mounted.current) setError(failure instanceof Error ? failure.message : 'Unable to review the current Project.'); }
    finally { operationPending.current = false; if (mounted.current) setBusy(false); }
  }

  async function archive() {
    if (!selected || operationPending.current) return;
    operationPending.current = true;
    setBusy(true); setError('');
    try {
      const project = confirmArchive;
      if (!project || project.id !== selected || selectionStale) throw new Error('Select a current Project before archiving.');
      const expected = { name: project.name, checkout_one: project.checkout_one, checkout_two: project.checkout_two, shared_folder: project.shared_folder };
      const response = await fetch(`/api/managed-projects/${encodeURIComponent(selected)}/archive`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(expected) });
      if (response.status === 409) {
        if (mounted.current) { setConflictedIds(previous => new Set(previous).add(selected)); setSelectionStale(true); setConfirmArchive(null); onInvalidate(); }
        throw new Error('Project changed or was archived. Review the current Project before archiving.');
      }
      if (!response.ok) throw new Error('Project could not be archived; refresh the Project list.');
      window.dispatchEvent(new Event('managed-projects-changed'));
      if (!mounted.current) return;
      setProjects(previous => (previous ?? []).filter(item => item.id !== selected));
      setSelected(''); setSelectionStale(true); onSelect(null); onInvalidate(); setEditing(null); setConfirmArchive(null);
    } catch (failure) { if (mounted.current) setError(failure instanceof Error ? failure.message : 'Project could not be archived.'); }
    finally { operationPending.current = false; if (mounted.current) setBusy(false); }
  }

  return (
    <section className="managed-projects" aria-label="Managed Projects">
      <h2>Managed Projects</h2>
      {error && <p role="alert">{error}</p>}
      {projects && (
        <>
          <label>Project <select value={selectionStale ? '' : selected} disabled={busy} onChange={(event) => {
            if (operationPending.current) return;
            const id = event.target.value;
            if ((!id && selectionStale) || conflictedIds.has(id)) return;
            setSelected(id); setSelectionStale(false); setEditing(null); setConfirmArchive(null); setCurrentReview(null);
            const project = projects.find((entry) => entry.id === id);
            onSelect(project ?? null);
          }}>
            <option value="">Select a Project</option>
            {projects.map((project) => <option key={project.id} value={project.id} disabled={conflictedIds.has(project.id)}>{project.name}</option>)}
          </select></label>
          {selectionStale && <div><p role="status">Project changed or is unavailable. Select a current Project or choose ordinary creation before sending.</p>
            <button type="button" disabled={busy} onClick={() => {
              setSelected(''); setSelectionStale(false); setEditing(null); setConfirmArchive(null); setCurrentReview(null); setError('');
              onSelect(null);
            }}>Use ordinary creation</button></div>}
          {selected && <>
            {!selectionStale && <p>Enter an objective below and send it to create a Project conversation.</p>}
            {!editing && !selectionStale && selectedAdvisory && <p role="status">{selectedAdvisory}</p>}
            {!editing && selectedProject && <button type="button" disabled={busy} onClick={() => {
              setEditing(selectedProject);
              setEditAdvisory(selectedAdvisory);
            }}>Edit Project</button>}
            {editing && <form key={editing.id} onChange={event => setEditAdvisory(rootNameAdvisory(readRecipe(event.currentTarget)))} onSubmit={event => void update(event)}>
              <p>Changes apply to future conversations only; existing conversations retain their captured roots.</p>
              <fieldset disabled={busy}><label>Name <input name="name" required defaultValue={editing.name} /></label>
              <label>Git checkout 1 <input name="checkout_one" required defaultValue={editing.checkout_one} /></label>
              <label>Git checkout 2 <input name="checkout_two" defaultValue={editing.checkout_two ?? ''} /></label>
              <label>Shared folder <input name="shared_folder" defaultValue={editing.shared_folder ?? ''} /></label></fieldset>
              <button type="button" disabled={busy} onClick={() => void reviewCurrent()}>Review current Project</button>
              {currentReview === 'unavailable' && <p>Current Project is archived or unavailable.</p>}
              {currentReview && currentReview !== 'unavailable' && <div>
                <p>Current: {currentReview.name}; {currentReview.checkout_one}; {currentReview.checkout_two ?? '(absent)'}; {currentReview.shared_folder ?? '(absent)'}</p>
                <button type="button" disabled={busy} onClick={() => { setEditing(currentReview); setCurrentReview(null); setError(''); }}>Use reviewed version as save baseline</button>
              </div>}
              {editAdvisory && <p role="status">{editAdvisory}</p>}
              <button type="submit" disabled={busy}>Save changes</button>
              <button type="button" disabled={busy} onClick={() => setEditing(null)}>Cancel edit</button>
            </form>}
            {!confirmArchive ? <button type="button" disabled={busy || selectionStale} onClick={() => setConfirmArchive(projects.find(item => item.id === selected) ?? null)}>Archive Project</button> : <div>
              <p>Archive this Project? Existing conversations and History remain unchanged.</p>
              <button type="button" disabled={busy} onClick={() => void archive()}>Confirm archive</button>
              <button type="button" disabled={busy} onClick={() => setConfirmArchive(null)}>Cancel archive</button>
            </div>}
          </>}
          <details>
            <summary>Save a Project</summary>
            <form onSubmit={(event) => void save(event)}>
              <label>Name <input required value={name} onChange={(event) => setName(event.target.value)} /></label>
              <label>Git checkout 1 <input required value={checkoutOne} onChange={(event) => setCheckoutOne(event.target.value)} /></label>
              <label>Git checkout 2 (optional) <input aria-label="Git checkout 2" required={!!sharedFolder} value={checkoutTwo} onChange={(event) => setCheckoutTwo(event.target.value)} /></label>
              <label>Shared folder (required with checkout 2) <input aria-label="Shared folder" required={!!checkoutTwo} value={sharedFolder} onChange={(event) => setSharedFolder(event.target.value)} /></label>
              {createAdvisory && <p role="status">{createAdvisory}</p>}
              <button type="submit" disabled={busy}>Save Project</button>
            </form>
          </details>
        </>
      )}
    </section>
  );
}
