import { useEffect, useState } from 'react';

export function ManagedEditRecoveryLink({ conversationId, activity }: { conversationId: string; activity: string }) {
  const [project, setProject] = useState<{ name: string; archived: boolean } | null>(null);
  const [status, setStatus] = useState<'loading' | 'none' | 'available' | 'error'>('loading');
  const url = `/api/managed-projects/conversations/${encodeURIComponent(conversationId)}/edit-recovery`;

  useEffect(() => {
    const controller = new AbortController();
    setStatus('loading');
    setProject(null);
    void fetch(`/api/managed-projects/conversations/${encodeURIComponent(conversationId)}/project`, { signal: controller.signal })
      .then(async response => { if (response.ok) setProject(await response.json() as { name: string; archived: boolean }); })
      .catch(() => {});
    void fetch(url, { signal: controller.signal })
      .then(async (response) => {
        if (response.status === 404) { setStatus('none'); return; }
        if (!response.ok) throw new Error('Recovery lookup failed');
        const page: { records: unknown[] } = await response.json();
        setStatus(page.records.length ? 'available' : 'none');
      })
      .catch(() => { if (!controller.signal.aborted) setStatus('error'); });
    return () => controller.abort();
  }, [url, activity, conversationId]);

  return <>
    {project?.archived && <p>Archived Project: {project.name}</p>}
    {status === 'error' && <p role="status">Managed edit recovery could not be checked.</p>}
    {status === 'available' && <p><a href={url} target="_blank" rel="noreferrer">Managed edit recovery records and guidance</a></p>}
  </>;
}
