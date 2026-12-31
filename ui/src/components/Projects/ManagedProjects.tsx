import { useEffect, useState } from 'react';
import type { FormEvent } from 'react';
import './ManagedProjects.css';

export type ManagedProject = {
  id: string;
  name: string;
  checkout_one: string;
  checkout_two: string | null;
  shared_folder: string | null;
};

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

export function ManagedProjects({ onSelect }: { onSelect: (project: ManagedProject | null) => void }) {
  const [projects, setProjects] = useState<ManagedProject[] | null>(null);
  const [selected, setSelected] = useState('');
  const [name, setName] = useState('');
  const [checkoutOne, setCheckoutOne] = useState('');
  const [checkoutTwo, setCheckoutTwo] = useState('');
  const [sharedFolder, setSharedFolder] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    void fetch('/api/managed-projects', { signal: controller.signal })
      .then(async (response) => {
        if (response.ok) setProjects(await response.json() as ManagedProject[]);
        else if (response.status !== 404) setError('Unable to load managed Projects.');
      })
      .catch(() => { if (!controller.signal.aborted) setError('Unable to load managed Projects.'); });
    return () => controller.abort();
  }, []);

  if (projects === null && !error) return null;

  async function save(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError('');
    try {
      const response = await fetch('/api/managed-projects', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name, checkout_one: checkoutOne, checkout_two: checkoutTwo || null, shared_folder: sharedFolder || null }),
      });
      if (!response.ok) throw new Error('Project could not be saved. Supply one Git checkout, or two distinct Git checkouts and a shared folder.');
      const project = await response.json() as ManagedProject;
      setProjects((previous) => [...(previous ?? []), project]);
      setSelected(project.id);
      onSelect(project);
      setName(''); setCheckoutOne(''); setCheckoutTwo(''); setSharedFolder('');
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : 'Project could not be saved.');
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="managed-projects" aria-label="Managed Projects">
      <h2>Managed Projects</h2>
      {error && <p role="alert">{error}</p>}
      {projects && (
        <>
          <label>Project <select value={selected} onChange={(event) => {
            const id = event.target.value;
            setSelected(id);
            const project = projects.find((entry) => entry.id === id);
            onSelect(project ?? null);
          }}>
            <option value="">Select a Project</option>
            {projects.map((project) => <option key={project.id} value={project.id}>{project.name}</option>)}
          </select></label>
          {selected && <p>Enter an objective below and send it to create a managed Project conversation.</p>}
          <details>
            <summary>Save a Project</summary>
            <form onSubmit={(event) => void save(event)}>
              <label>Name <input required value={name} onChange={(event) => setName(event.target.value)} /></label>
              <label>Git checkout 1 <input required value={checkoutOne} onChange={(event) => setCheckoutOne(event.target.value)} /></label>
              <label>Git checkout 2 (optional) <input aria-label="Git checkout 2" required={!!sharedFolder} value={checkoutTwo} onChange={(event) => setCheckoutTwo(event.target.value)} /></label>
              <label>Shared folder (required with checkout 2) <input aria-label="Shared folder" required={!!checkoutTwo} value={sharedFolder} onChange={(event) => setSharedFolder(event.target.value)} /></label>
              <button type="submit" disabled={busy}>Save Project</button>
            </form>
          </details>
        </>
      )}
    </section>
  );
}
