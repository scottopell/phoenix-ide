import { useEffect, useState } from 'react';

export function ManagedEditRecoveryLink({ conversationId, activity }: { conversationId: string; activity: string }) {
  const [status, setStatus] = useState<'loading' | 'none' | 'available' | 'error'>('loading');
  const url = `/api/managed-projects/conversations/${encodeURIComponent(conversationId)}/edit-recovery`;

  useEffect(() => {
    const controller = new AbortController();
    setStatus('loading');
    void fetch(url, { signal: controller.signal })
      .then(async (response) => {
        if (response.status === 404) { setStatus('none'); return; }
        if (!response.ok) throw new Error('Recovery lookup failed');
        const page: { records: unknown[] } = await response.json();
        setStatus(page.records.length ? 'available' : 'none');
      })
      .catch(() => { if (!controller.signal.aborted) setStatus('error'); });
    return () => controller.abort();
  }, [url, activity]);

  if (status === 'error') return <p role="status">Managed edit recovery could not be checked.</p>;
  if (status !== 'available') return null;
  return <p><a href={url} target="_blank" rel="noreferrer">Managed edit recovery records and guidance</a></p>;
}
