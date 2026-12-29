import { useEffect, useState } from 'react';
import type { Capture } from './capture';

export function Meter({ capture }: { capture: Capture }) {
  const [start] = useState(() => performance.now());
  const [elapsed, setElapsed] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => setElapsed(performance.now() - start), 80);
    return () => clearInterval(timer);
  }, [start]);
  const seconds = Math.floor(elapsed / 1000);
  return <>
    <span className="dictation-time" role="timer" aria-label="Recording time">{Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}</span>
    <svg aria-hidden="true" viewBox="0 0 132 32" preserveAspectRatio="none" className="dictation-wave">
      {Array.from(capture.peaks, (peak, i) => <rect key={i} x={i * 3} width="2" rx="1" y={15 - peak * 0.14} height={2 + peak * 0.28} />)}
    </svg>
  </>;
}
