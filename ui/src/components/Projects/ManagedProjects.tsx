import { useEffect, useState } from 'react';
import type { FormEvent } from 'react';
import './ManagedProjects.css';

type ManagedProject = {
  id: string;
  name: string;
  checkout_one: string;
  checkout_two: string;
  shared_folder: string;
};

export function ManagedProjects() {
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
        body: JSON.stringify({ name, checkout_one: checkoutOne, checkout_two: checkoutTwo, shared_folder: sharedFolder }),
      });
      if (!response.ok) throw new Error('Project could not be saved. Check that both checkouts and the shared folder are valid and distinct.');
      const project = await response.json() as ManagedProject;
      setProjects((previous) => [...(previous ?? []), project]);
      setSelected(project.id);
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
          <label>Project <select value={selected} onChange={(event) => setSelected(event.target.value)}>
            <option value="">Select a Project</option>
            {projects.map((project) => <option key={project.id} value={project.id}>{project.name}</option>)}
          </select></label>
          {selected && <p>Starting a managed Project conversation is not available yet.</p>}
          <details>
            <summary>Save a Project</summary>
            <form onSubmit={(event) => void save(event)}>
              <label>Name <input required value={name} onChange={(event) => setName(event.target.value)} /></label>
              <label>Git checkout 1 <input required value={checkoutOne} onChange={(event) => setCheckoutOne(event.target.value)} /></label>
              <label>Git checkout 2 <input required value={checkoutTwo} onChange={(event) => setCheckoutTwo(event.target.value)} /></label>
              <label>Shared folder <input required value={sharedFolder} onChange={(event) => setSharedFolder(event.target.value)} /></label>
              <button type="submit" disabled={busy}>Save Project</button>
            </form>
          </details>
        </>
      )}
    </section>
  );
}
