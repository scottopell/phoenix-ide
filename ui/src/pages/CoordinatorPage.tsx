import { lazy, Suspense, useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { Link, useLocation, useNavigate, useParams } from 'react-router-dom';
import { api, type ActiveCoordinatorWatch, type LiveCoordinatorBashHandle } from '../api';
import { AutomaticContinuationControl } from '../components/AutomaticContinuationControl';
import { CoordinatorLanguageControl } from '../components/CoordinatorLanguageControl';
import { CoordinatorQuestionDock } from '../components/CoordinatorQuestionDock';
import { EmberRecapPanel } from '../components/EmberRecapPanel';
import { coordinatorConversationLinkState } from '../components/conversationReturnOrigin';
import { COORDINATOR_QUICK_ACTION } from './coordinatorBriefing';
import './CoordinatorPage.css';
import { useConversationViewJourney } from '../hooks/useConversationViewJourney';
import { decodedRouteReference, transcriptSelector } from '../transcriptReference';

const ProductConversationPage = lazy(() =>
  import('./ProductConversationPage').then((module) => ({ default: module.ProductConversationPage })),
);

interface CoordinatorPageFixtureData {
  coordinatorId: string;
  conversation: ReactNode;
}

function humanizeState(state: string): string {
  return state.replaceAll('_', ' ').replace(/^./, (first) => first.toUpperCase());
}

type ActivityCount = number | null;

const WATCH_POLL_INTERVAL_MS = 12_000;

function GlobalActiveWatches({ onCount }: { onCount: (count: ActivityCount) => void }) {
  const location = useLocation();
  const [watches, setWatches] = useState<ActiveCoordinatorWatch[]>([]);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    let inFlight = false;
    // A resume or reconnect during a request may not trust its answer.
    let pending = false;
    const refresh = async () => {
      if (inFlight) return;
      inFlight = true;
      do {
        pending = false;
        try {
          const value = await api.listActiveCoordinatorWatches();
          if (!cancelled) { setWatches(value); setError(null); onCount(value.length); }
        } catch {
          if (!cancelled) { setError('Could not refresh active watches'); onCount(null); }
        }
      } while (pending && !cancelled && document.visibilityState === 'visible');
      inFlight = false;
    };
    const poll = () => {
      if (document.visibilityState === 'visible') void refresh();
    };
    const resume = () => {
      if (document.visibilityState !== 'visible') return;
      pending = true;
      void refresh();
    };
    void refresh();
    const timer = window.setInterval(poll, WATCH_POLL_INTERVAL_MS);
    document.addEventListener('visibilitychange', resume);
    window.addEventListener('online', resume);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', resume);
      window.removeEventListener('online', resume);
    };
  }, [onCount]);

  if (watches.length === 0 && !error) return null;
  return (
    <section className="global-active-watches" aria-label="Active watches">
      <strong>Watching</strong>
      {error && <span className="coordinator-error" role="status">{error}</span>}
      {watches.map((watch) => {
        const originPath = `${location.pathname}${location.search}${location.hash}`;
        const convTo = `/c/${encodeURIComponent(watch.product_conversation_id)}`;
        const transcriptTo = `/c/${encodeURIComponent(watch.transcript_slug || watch.transcript_id)}`;
        return (
        <div className="global-active-watch" key={watch.product_conversation_id}>
          <div>
            <Link to={convTo} state={coordinatorConversationLinkState(originPath, convTo)}>{watch.display_name}</Link>
            <span>{humanizeState(watch.state)}</span>
          </div>
          <Link to={transcriptTo} state={coordinatorConversationLinkState(originPath, transcriptTo)}>current transcript</Link>
          <details className="global-activity-metadata">
            <summary>Details</summary>
            {watch.project_path && <code>{watch.project_path}</code>}
            <code title="ProductConversation ID">{watch.product_conversation_id}</code>
          </details>
        </div>
        );
      })}
    </section>
  );
}

function GlobalLiveCommands({ onCount }: { onCount: (count: ActivityCount) => void }) {
  const location = useLocation();
  const [handles, setHandles] = useState<LiveCoordinatorBashHandle[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [stopping, setStopping] = useState<Set<string>>(() => new Set());

  useEffect(() => {
    let cancelled = false;
    let inFlight = false;
    const refresh = async () => {
      if (inFlight) return;
      inFlight = true;
      try {
        const value = await api.listLiveCoordinatorBashHandles();
        if (!cancelled) { setHandles(value); setError(null); onCount(value.length); }
      } catch (reason) {
        if (!cancelled) { setError(reason instanceof Error ? reason.message : 'Failed to load live commands'); onCount(null); }
      } finally {
        inFlight = false;
      }
    };
    void refresh();
    const timer = window.setInterval(() => void refresh(), 5_000);
    return () => { cancelled = true; window.clearInterval(timer); };
  }, [onCount]);

  const inspectTarget = (handleId: string) => {
    const search = new URLSearchParams(location.search);
    search.set('viewer', 'inspect');
    search.set('handle', handleId);
    return { pathname: location.pathname, search: `?${search.toString()}`, hash: location.hash };
  };

  if (handles.length === 0 && !error) return null;
  return (
    <section className="global-live-commands" aria-label="Running commands">
      <strong>Running</strong>
      {error && <span className="global-live-commands-error" role="status">{error}</span>}
      {handles.map((handle) => (
        <div className="global-live-command" key={handle.handle_id}>
          <div>
            {handle.label && <strong>{handle.label}</strong>}
            <code>{handle.command}</code>
            <span>Started {new Date(handle.started_at_ms).toLocaleString()}</span>
            <details className="global-activity-metadata">
              <summary>Details</summary>
              <code>{handle.cwd}</code>
              <code>{handle.handle_id}</code>
            </details>
          </div>
          <div className="global-live-command-actions">
            <Link to={inspectTarget(handle.handle_id)}>output →</Link>
            {handle.can_stop && <button type="button" disabled={stopping.has(handle.handle_id)} onClick={() => {
              setStopping((current) => new Set(current).add(handle.handle_id));
              void api.stopLiveCoordinatorBashHandle(handle.handle_id)
                .then(() => undefined)
                .catch((reason: unknown) => setError(reason instanceof Error ? reason.message : 'Failed to stop command'))
                .finally(() => setStopping((current) => {
                  const next = new Set(current);
                  next.delete(handle.handle_id);
                  return next;
                }));
            }}>{stopping.has(handle.handle_id) ? 'stopping…' : 'stop'}</button>}
          </div>
        </div>
      ))}
    </section>
  );
}

export function CoordinatorPage({ fixtureData }: { fixtureData?: CoordinatorPageFixtureData }) {
  const journey = useConversationViewJourney('global');
  const navigate = useNavigate();
  const location = useLocation();
  const locationRef = useRef(location);
  locationRef.current = location;
  const { slug: routeSlug } = useParams<{ slug: string }>();
  const slug = routeSlug === undefined ? undefined : decodedRouteReference(location.pathname);
  const invalidRoute = routeSlug !== undefined && slug === undefined;
  const sourceQuery = new URLSearchParams(location.search);
  const sourceSelector = transcriptSelector(location.search);
  const sourceSelectionKey = JSON.stringify([slug, invalidRoute, sourceSelector, sourceSelector.kind === 'absent' && sourceQuery.has('source_tool')]);
  const [resolvedSourceSelectionKey, setResolvedSourceSelectionKey] = useState(sourceSelectionKey);
  const [failure, setFailure] = useState<{ selectionKey: string; message: string } | null>(null);
  const error = failure?.selectionKey === sourceSelectionKey ? failure.message : null;
  const [loading, setLoading] = useState(!fixtureData);
  const [resolvedCoordinatorId, setResolvedCoordinatorId] = useState<string | null>(fixtureData?.coordinatorId ?? null);
  const [topologyRevision, setTopologyRevision] = useState(0);
  useEffect(() => { if (error) journey.finish('failed'); }, [error, journey]);
  const [watchCount, setWatchCount] = useState<ActivityCount>(null);
  const [runningCount, setRunningCount] = useState<ActivityCount>(null);
  const [automaticContinuationStatus, setAutomaticContinuationStatus] = useState('…');
  const [automaticContinuationAttention, setAutomaticContinuationAttention] = useState<string | null>(null);

  useEffect(() => {
    const refresh = () => setTopologyRevision((value) => value + 1);
    window.addEventListener('phoenix:automatic-continuation-updated', refresh);
    return () => window.removeEventListener('phoenix:automatic-continuation-updated', refresh);
  }, []);

  useEffect(() => {
    if (fixtureData) return;
    setLoading(true);
    let cancelled = false;
    setFailure(null);
    api.ensureGlobalCoordinator()
      .then(async (coordinator) => {
        if (cancelled) return;
        window.dispatchEvent(new CustomEvent('phoenix:coordinator-ready', {
          detail: { conversation: coordinator.conversation },
        }));
        const query = new URLSearchParams(locationRef.current.search);
        const pins = query.getAll('source_transcript');
        const pinnedSource = pins.length > 0 || query.has('source_tool');
        const selector = transcriptSelector(locationRef.current.search);
        if (invalidRoute || selector.kind === 'invalid') {
          setFailure({ selectionKey: sourceSelectionKey, message: 'Original source conversation unavailable' });
          return;
        }
        if (selector.kind === 'transcript') {
          const pin = selector.id;
          const [owner, selected, exact] = await Promise.all([
            api.resolveCoordinatorRoute(slug ?? coordinator.conversation.id),
            api.resolveCoordinatorRoute(pin),
            api.getConversation(pin),
          ]);
          if (cancelled) return;
          if (exact.conversation.id !== pin || !owner.coordinator_id || owner.coordinator_id !== selected.coordinator_id) {
            setFailure({ selectionKey: sourceSelectionKey, message: 'Original source conversation unavailable' });
            return;
          }
          setResolvedSourceSelectionKey(sourceSelectionKey);
          if (resolvedCoordinatorId === null) {
            setResolvedCoordinatorId(pin);
            if (slug !== undefined && slug !== pin) navigate({ pathname: '/global', search: locationRef.current.search, hash: locationRef.current.hash }, { replace: true, state: locationRef.current.state });
          }
          return;
        }
        if (!slug || slug === coordinator.conversation.id) {
          setResolvedSourceSelectionKey(sourceSelectionKey);
          setResolvedCoordinatorId(current => current ?? coordinator.conversation.id);
          if (!slug) navigate(`/global/${encodeURIComponent(coordinator.conversation.id)}${locationRef.current.search}${locationRef.current.hash}`, { replace: true, state: locationRef.current.state });
        } else {
          api.resolveCoordinatorRoute(slug)
            .then(({ coordinator_id }) => {
              if (cancelled) return;
              if (coordinator_id) {
                setResolvedSourceSelectionKey(sourceSelectionKey);
                setResolvedCoordinatorId(current => current ?? slug);
              } else if (pinnedSource) {
                setFailure({ selectionKey: sourceSelectionKey, message: "Original source conversation unavailable" });
              } else {
                navigate(`/global/${encodeURIComponent(coordinator.conversation.id)}${locationRef.current.search}${locationRef.current.hash}`, { replace: true, state: locationRef.current.state });
              }
            })
            .catch(() => {
              if (!cancelled && pinnedSource) setFailure({ selectionKey: sourceSelectionKey, message: "Original source conversation unavailable" });
              else if (!cancelled) navigate(`/global/${encodeURIComponent(coordinator.conversation.id)}${locationRef.current.search}${locationRef.current.hash}`, { replace: true, state: locationRef.current.state });
            });
        }
        setFailure(null);
      })
      .catch((e) => {
        if (!cancelled) setFailure({ selectionKey: sourceSelectionKey, message: e instanceof Error ? e.message : String(e) });
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => { cancelled = true; };
  }, [fixtureData, navigate, slug, invalidRoute, sourceSelectionKey, topologyRevision, location.search, resolvedCoordinatorId]);

  const handleAutomaticContinuationStatus = useCallback((status: string, attention: string | null) => {
    setAutomaticContinuationStatus(status);
    setAutomaticContinuationAttention(attention);
  }, []);

  const stateBarExtension = fixtureData ? undefined : {
    summary: (
      <span className="global-statebar-summary">
        <span>Watching {watchCount ?? '…'}</span>
        <span>Running {runningCount ?? '…'}</span>
        <span className="global-statebar-summary__auto" title={`Auto-continue ${automaticContinuationStatus}`}>Auto {automaticContinuationStatus}</span>
      </span>
    ),
    details: (
      <div className="global-statebar-activity__details">
        <CoordinatorLanguageControl />
        <AutomaticContinuationControl
          scope={{ kind: 'coordinator' }}
          onStatusChange={handleAutomaticContinuationStatus}
        />
        <GlobalActiveWatches onCount={setWatchCount} />
        <GlobalLiveCommands onCount={setRunningCount} />
      </div>
    ),
    attention: automaticContinuationAttention,
  };

  return (
    <main className="coordinator-page" ref={journey.attach}>
      {error && <div className="coordinator-error coordinator-page-status">{error}</div>}
      {loading ? <div className="coordinator-muted coordinator-page-status">Loading Ember…</div> : null}



      {!fixtureData && !error && resolvedCoordinatorId !== null && sourceSelector.kind === 'absent' && <EmberRecapPanel />}
      {!fixtureData && <CoordinatorQuestionDock />}
      <section className="coordinator-conversation" aria-label="Ember conversation" hidden={!!error || resolvedSourceSelectionKey !== sourceSelectionKey}>
        {resolvedCoordinatorId !== null ? fixtureData?.conversation ?? (
          <Suspense fallback={<div className="coordinator-muted">Loading Ember conversation…</div>}>
            <ProductConversationPage journey={journey} productId={resolvedCoordinatorId ?? undefined} globalShell={{ composerQuickAction: COORDINATOR_QUICK_ACTION, stateBarExtension }} />
          </Suspense>
        ) : null}
      </section>
    </main>
  );
}
