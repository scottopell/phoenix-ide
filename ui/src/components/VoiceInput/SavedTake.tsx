import { useEffect, useRef, useState } from 'react';
import { openJournal, type Take, wavPart } from './journal';
import { routeLabel } from './destination';

const partSize = 300 * 16_000;

export function SavedTake({ take, available, recover }: {
  take: Take; available: boolean; recover: (take: Take, discard: boolean) => void;
}) {
  const [size, setSize] = useState(0);
  const [part, setPart] = useState(0);
  const [wav, setWav] = useState<string>();
  const [error, setError] = useState(false);
  const [mode, setMode] = useState<'idle' | 'exporting' | 'closing'>('idle');
  const exporting = mode === 'exporting';
  const pending = useRef<Promise<void>>(Promise.resolve());
  useEffect(() => {
    if (!exporting) return;
    let active = true;
    let url: string | undefined;
    pending.current = pending.current.then(async () => {
      if (!active) return;
      const db = await openJournal(take, true);
      try {
        const count = await db.lastSample();
        if (!active) return;
        setSize(count);
        const blob = await wavPart(db, part * partSize, Math.min(count, (part + 1) * partSize));
        if (!active) return;
        url = URL.createObjectURL(blob);
        setWav(url);
      } finally { await db.close(false); }
    }).catch(() => { if (active) setError(true); });
    return () => { active = false; if (url) URL.revokeObjectURL(url); };
  }, [take, part, exporting]);
  function select(index: number) { setPart(index); setWav(undefined); setError(false); }
  function toggleExport() {
    select(0);
    if (mode === 'idle') setMode('exporting');
    else if (exporting) {
      setMode('closing');
      void pending.current.then(() => setMode('idle'));
    }
  }
  return <div className="dictation-recovery">
    <span>{new Date(take.started).toLocaleString()} · {routeLabel(take.destination)}</span>
    <button type="button" disabled={!available || mode !== 'idle'} onClick={() => recover(take, false)}>
      {take.destination.location === 'mac' ? 'Transcribe with current This Mac settings' : 'Transcribe saved audio'}
    </button>
    <button type="button" disabled={mode !== 'idle'} onClick={() => recover(take, true)}>Discard saved audio</button>
    <button type="button" disabled={mode === 'closing'} onClick={toggleExport}>
      {mode === 'closing' ? 'Closing export…' : exporting ? 'Close export' : 'Export WAV'}
    </button>
    {exporting && <div>
      {size > partSize && <select aria-label="Five-minute audio part" value={part} onChange={e => select(Number(e.target.value))}>
        {Array.from({ length: Math.ceil(size / partSize) }, (_, i) => <option key={i} value={i}>Part {i + 1} · {i * 5}:00</option>)}
      </select>}
      {error ? 'Recording unavailable or open elsewhere.' : wav
        ? <a href={wav} download={`dictation-${take.started}-${part + 1}.wav`}>Save WAV{size > partSize && ` part ${part + 1}`}</a>
        : 'Preparing audio…'}
    </div>}
  </div>;
}
