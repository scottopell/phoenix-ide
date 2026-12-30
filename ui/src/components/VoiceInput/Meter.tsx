import type { Recording } from './recording';
import { useEffect, useState } from 'react';
import type { Capture } from './capture';

export function Meter({ capture, recording }: { capture: Capture; recording: Recording }) {
  const [, refresh] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => refresh(n => n + 1), 80);
    return () => clearInterval(timer);
  }, []);
  const seconds = Math.floor(recording.elapsed);
  return <>
    <span className="dictation-time" role="timer" aria-label="Recording time">{Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}</span>
    <svg aria-hidden="true" viewBox="0 0 132 32" preserveAspectRatio="none" className="dictation-wave">
      {Array.from(capture.peaks, (peak, i) => <rect key={i} x={i * 3} width="2" rx="1" y={15 - peak * 0.14} height={2 + peak * 0.28} />)}
    </svg>
    {(recording.preview || recording.tentative) && <small className="dictation-preview">
      {recording.preview} {recording.tentative && <em>Preview: {recording.tentative}</em>}
    </small>}
  </>;
}

export function Progress({ recording }: { recording: Recording }) {
  const [, refresh] = useState(0);
  useEffect(() => {
    const timer = setInterval(() => refresh(n => n + 1), 300);
    return () => clearInterval(timer);
  }, []);
  return <span role="status">Transcribing {Math.floor(recording.processed)} / {Math.ceil(recording.seconds)}s
    {recording.preview && <small className="dictation-preview">{recording.preview}</small>}
  </span>;
}
