import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { Capture } from './capture';
import type { Recording } from './recording';

function clock(seconds: number) {
  const digits = (n: number) => String(Math.floor(n)).padStart(2, '0');
  const hours = seconds >= 3600 ? `${Math.floor(seconds / 3600)}:` : '';
  return `${hours}${digits((seconds / 60) % 60)}:${digits(seconds % 60)}`;
}

function Preview({ text, tentative }: { text: string; tentative?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const node = ref.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [text, tentative]);
  if (!text && !tentative) return null;
  return <div className="dictation-preview" ref={ref}>
    {text} {tentative && <em>Preview: {tentative}</em>}
  </div>;
}

// Capture already applies a square root; 8 is about 100 PCM units. The
// 90th percentile keeps a single pop from flattening the next syllable.
const quiet = 8;
function Wave({ peaks }: { peaks: Uint8Array }) {
  const sorted = peaks.slice().sort();
  const ceiling = Math.max(32, sorted[Math.floor(sorted.length * 0.9)] ?? 0);
  const audible = peaks.some(peak => peak > quiet);
  return <div className="dictation-wave" role="img" aria-label={audible ? 'Audio detected' : 'Quiet input'}>
    {Array.from(peaks, (peak, i) => {
      const level = Math.max(0, Math.min(1, (peak - quiet) / (ceiling - quiet)));
      return <span key={i} style={{ height: `${2 + Math.round(level * 30)}px` }} />;
    })}
  </div>;
}

export function Meter({ capture, recording }: { capture: Capture; recording: Recording }) {
  const [, refresh] = useState(0);
  useEffect(() => {
    const motion = window.matchMedia?.('(prefers-reduced-motion: reduce)');
    let timer: number;
    function schedule() {
      window.clearInterval(timer);
      timer = window.setInterval(() => refresh(n => n + 1), motion?.matches ? 250 : 60);
    }
    schedule();
    motion?.addEventListener('change', schedule);
    return () => {
      window.clearInterval(timer);
      motion?.removeEventListener('change', schedule);
    };
  }, []);
  return <>
    <div className="dictation-meter">
      <span className="dictation-time" role="timer" aria-label="Recording time">{clock(recording.elapsed)}</span>
      <Wave peaks={capture.peaks} />
    </div>
    <Preview text={recording.preview} tentative={recording.tentative} />
  </>;
}

export function Progress({ recording }: { recording: Recording }) {
  const [, refresh] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => refresh(n => n + 1), 300);
    return () => window.clearInterval(timer);
  }, []);
  const { processed, seconds, preview } = recording;
  const duration = Math.max(seconds, recording.elapsed);
  const label = duration ? `${clock(processed)} / ${clock(Math.ceil(duration))}` : 'Preparing…';
  return <>
    <div className="dictation-meter">
      <span className="dictation-time">{label}</span>
      <progress aria-label="Transcription progress" aria-valuetext={label}
        value={duration ? processed / duration : undefined} />
    </div>
    <Preview text={preview} />
  </>;
}
