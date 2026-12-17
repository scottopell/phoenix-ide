import { useEffect, useState } from 'react';
import { api, type DirectTurnCancellationReceipt } from '../api';

const description: Record<DirectTurnCancellationReceipt['kind'], string> = {
  explicit_stop: 'Stopped by an explicit Stop',
  runtime_interruption: 'Interrupted by the runtime',
  unknown: 'Cancelled · cause unknown',
};

export function DirectTurnCancellationStatus({
  conversationId, phaseSequence, stopHistoryRefresh, connected,
}: {
  conversationId: string;
  phaseSequence: number;
  stopHistoryRefresh: number;
  connected: boolean;
}) {
  const [receipt, setReceipt] = useState<DirectTurnCancellationReceipt | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    void api.getLastDirectTurnCancellation(conversationId, controller.signal).then((result) => {
      if (!controller.signal.aborted) setReceipt(result);
    }).catch(() => {
      if (!controller.signal.aborted) setReceipt(null);
    });
    return () => controller.abort();
  }, [conversationId, phaseSequence, stopHistoryRefresh, connected]);

  if (!receipt) return null;
  return (
    <div className="terminal-banner" role="status">
      <span title={`Transcript ${receipt.transcript_id}, settled generation ${receipt.settled_generation}`}>
        Cancellation history · turn {receipt.turn_id}: {description[receipt.kind]}
      </span>
    </div>
  );
}
