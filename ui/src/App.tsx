import { lazy, Suspense, useState, useEffect, useLayoutEffect, useCallback, useRef } from 'react';
import { useConversationViewJourney } from './hooks/useConversationViewJourney';
import { generateUUID } from './utils/uuid';
import { BrowserRouter, Routes, Route, useNavigate, useLocation, useMatch } from 'react-router-dom';
import { decodedRouteReference, transcriptSelector } from './transcriptReference';
import { DesktopLayout } from './components/DesktopLayout';
import { ShortcutHelpPanel } from './components/ShortcutHelpPanel';
import { useGlobalKeyboardShortcuts, FocusScopeProvider } from './hooks';
import { useConversationTrailRouting } from './hooks/useConversationTrailRouting';
import { ThemeProvider } from './components/ThemeProvider';
import { DensityProvider } from './components/DensityProvider';
import { ConversationProvider } from './conversation';
import { ChainProvider } from './chain';
import { api, ApiResponseError } from './api';
import { ConversationReadinessProvider } from './contexts/ConversationReadinessContext';
import './index.css';
import './ConversationAliasFallback.css';

// Routes are code-split so the initial bundle only contains what the user
// actually needs to view the current page. Heavy dependencies that live in
// specific routes (react-syntax-highlighter, xterm, react-markdown) stay out
// of the main chunk until that route mounts.
const ConversationListPage = lazy(() =>
  import('./pages/ConversationListPage').then((m) => ({ default: m.ConversationListPage })),
);
const ProductConversationPage = lazy(() =>
  import('./pages/ProductConversationPage').then((m) => ({ default: m.ProductConversationPage })),
);
const EmbeddedConversationPage = lazy(() =>
  import('./pages/ConversationPage').then((m) => ({ default: m.EmbeddedConversationPage })),
);
const NewConversationPage = lazy(() =>
  import('./pages/NewConversationPage').then((m) => ({ default: m.NewConversationPage })),
);
const LoginPage = lazy(() =>
  import('./pages/LoginPage').then((m) => ({ default: m.LoginPage })),
);
const CodexLoginPage = lazy(() =>
  import('./pages/CodexLoginPage').then((m) => ({ default: m.CodexLoginPage })),
);
const AboutDeploymentPage = lazy(() =>
  import('./pages/AboutDeploymentPage').then((m) => ({ default: m.AboutDeploymentPage })),
);
const SharePage = lazy(() =>
  import('./pages/SharePage').then((m) => ({ default: m.SharePage })),
);
const UsagePage = lazy(() =>
  import('./pages/UsagePage').then((m) => ({ default: m.UsagePage })),
);
const CoordinatorPage = lazy(() =>
  import('./pages/CoordinatorPage').then((m) => ({ default: m.CoordinatorPage })),
);
const TerminalPage = lazy(() =>
  import('./pages/TerminalPage').then((m) => ({ default: m.TerminalPage })),
);
const SlackGatewayPage = lazy(() => import('./pages/SlackGatewayPage').then(m => ({ default: m.SlackGatewayPage })));
const McpConnectionsPage = lazy(() => import('./pages/McpConnectionsPage').then(m => ({ default: m.McpConnectionsPage })));
const LlmLanguagePage = lazy(() =>
  import('./pages/LlmLanguagePage').then((m) => ({ default: m.LlmLanguagePage })),
);
const GroundingPanelFixturePage = import.meta.env.DEV
  ? lazy(() => import('./pages/GroundingPanelFixturePage').then((m) => ({ default: m.GroundingPanelFixturePage })))
  : null;
const MobileConversationListFixturePage = import.meta.env.DEV
  ? lazy(() => import('./pages/MobileConversationListFixturePage').then((m) => ({ default: m.MobileConversationListFixturePage })))
  : null;

/** Route loading fallback — blank div sized to the viewport to avoid CLS. */
function RouteFallback({ viewRef }: { viewRef?: ((root: HTMLDivElement | null) => void) | undefined }) {
  return <div ref={viewRef} style={{ minHeight: '100vh' }} />;
}

type AuthState =
  | { status: 'checking' }
  | { status: 'authenticated' }
  | { status: 'login_required' }
  | { status: 'secure_context_required' };

// Wrapper component to use hooks inside router context
function AppRoutes() {
  useGlobalKeyboardShortcuts();
  useConversationTrailRouting();
  const [showHelp, setShowHelp] = useState(false);

  useEffect(() => {
    const handler = () => setShowHelp((prev) => !prev);
    window.addEventListener('toggle-shortcut-help', handler);
    return () => window.removeEventListener('toggle-shortcut-help', handler);
  }, []);

  return (
    <>
      <Suspense fallback={<RouteFallback />}>
        <Routes>
          {GroundingPanelFixturePage && (
            <Route path="/__qa/grounding-panel" element={<GroundingPanelFixturePage />} />
          )}
          {MobileConversationListFixturePage && (
            <Route path="/__qa/mobile-conversation-list" element={<MobileConversationListFixturePage />} />
          )}
          {/* Share view: minimal layout, no sidebar, no auth required */}
          <Route path="/s/:token" element={<SharePage />} />
          {/* Main app routes: full layout with sidebar */}
          <Route path="*" element={
            <DesktopLayout>
              <Routes>
                <Route path="/" element={<ConversationListPage />} />
                <Route path="/new" element={<NewConversationPage />} />
                <Route path="/terminal" element={<TerminalPage />} />
                <Route path="/c/:slug" element={<ConversationRouteRedirect />} />
                <Route path="/transcript" element={<ConversationRouteRedirect />} />
                <Route path="/product-conversations/:slug" element={<ConversationRouteRedirect />} />
                <Route path="/chains/:rootConvId" element={<ConversationRouteRedirect />} />
                <Route path="/codex/login" element={<CodexLoginPage />} />
                <Route path="/about" element={<AboutDeploymentPage />} />
                <Route path="/usage" element={<UsagePage />} />
                <Route path="/global" element={<CoordinatorPage />} />
                <Route path="/global/:slug" element={<CoordinatorPage />} />
                <Route path="/settings/slack" element={<SlackGatewayPage />} />
                <Route path="/settings/mcp" element={<McpConnectionsPage />} />
                <Route path="/settings/llm-language" element={<LlmLanguagePage />} />
              </Routes>
            </DesktopLayout>
          } />
        </Routes>
      </Suspense>
      <ShortcutHelpPanel visible={showHelp} onClose={() => setShowHelp(false)} />
    </>
  );
}

export function ProductConversationAliasRedirect({ reference }: { reference: string | undefined }) {
  const journey = useConversationViewJourney('ordinary');
  const journeyRef = useRef(journey);
  useLayoutEffect(() => { journeyRef.current = journey; }, [journey]);
  const navigate = useNavigate();
  const location = useLocation();
  const exactEntry = useMatch('/transcript') !== null;
  const [fallbackSnapshot, setFallbackSnapshot] = useState<{
    selectionKey: string;
    rowSlug: string;
    aggregateResolutionUnavailable: boolean;
  } | null>(null);
  const [resolvedProduct, setResolvedProduct] = useState<{ id: string; admittedJourney: ReturnType<typeof useConversationViewJourney> } | null>(null);
  const [validatedSelection, setValidatedSelection] = useState<string | null>(null);
  const [pinFailure, setPinFailure] = useState<{ selectionKey: string; message: string } | null>(null);
  const [retryToken, setRetryToken] = useState(0);
  const locationRef = useRef(location);
  locationRef.current = location;
  const selector = transcriptSelector(location.search);
  const pinned = selector.kind === 'transcript' ? selector.id : undefined;
  const invalidPin = selector.kind === 'invalid';
  const selectionKey = JSON.stringify([reference, selector, location.pathname]);
  const activeFallback = fallbackSnapshot?.selectionKey === selectionKey ? fallbackSnapshot : null;
  const pinError = pinFailure?.selectionKey === selectionKey ? pinFailure.message : null;

  useEffect(() => {
    if (!reference) {
      setFallbackSnapshot(null);
      return;
    }
    setValidatedSelection(null);
    setFallbackSnapshot(null);
    setPinFailure(null);
    if (invalidPin) {
      setPinFailure({ selectionKey, message: 'Invalid exact transcript reference.' });
      return;
    }
    let cancelled = false;
    const requestJourney = journeyRef.current;
    const peek = (id: string) => {
      const openId = generateUUID();
      const observation = requestJourney.requestStarted(openId);
      return api.getProductConversationSnapshot(id, {
        message_limit: 1,
        ...(observation ? { open_id: openId, onTelemetry: observation.response } : {}),
      });
    };
    api.resolveCoordinatorRoute(reference)
      .then(async ({ coordinator_id }) => {
        if (cancelled) return null;
        if (coordinator_id) {
          if (pinned !== undefined) {
            const [source, exact] = await Promise.all([api.resolveCoordinatorRoute(pinned), api.getConversation(pinned)]);
            if (exact.conversation.id !== pinned || source.coordinator_id !== coordinator_id) throw new Error('Transcript is not a member of this Global conversation');
          }
          if (!cancelled) navigate({
            pathname: pinned === undefined ? `/global/${encodeURIComponent(reference)}` : '/global',
            search: locationRef.current.search,
            hash: locationRef.current.hash,
          }, { replace: true, state: locationRef.current.state });
          return null;
        }
        return peek(reference);
      })
      .then(async (snapshot) => {
        if (!snapshot) return;
        if (!cancelled) {
          if (pinned !== undefined) {
            const source = await peek(pinned);
            if (source.product_conversation_id !== snapshot.product_conversation_id || source.requested_transcript_row_id !== pinned) {
              throw new Error('Transcript is not a member of this conversation');
            }
            if (!cancelled) {
              setResolvedProduct({ id: snapshot.product_conversation_id, admittedJourney: requestJourney });
              setValidatedSelection(selectionKey);
              if (exactEntry) {
                navigate({
                  pathname: snapshot.canonical_route,
                  search: locationRef.current.search,
                  hash: locationRef.current.hash,
                }, { replace: true, state: locationRef.current.state });
              }
            }
            return;
          }
          if (!locationRef.current.pathname.startsWith('/product-conversations/') &&
              snapshot.requested_transcript_row_id === reference && reference !== snapshot.product_conversation_id
              && (locationRef.current.state as { chapterSelection?: unknown } | null)?.chapterSelection !== 'pending') {
            const query = new URLSearchParams(locationRef.current.search);
            query.set('source_transcript', reference);
            navigate({ pathname: locationRef.current.pathname, search: query.toString(), hash: locationRef.current.hash }, { replace: true, state: locationRef.current.state });
            return;
          }
          setResolvedProduct({ id: snapshot.product_conversation_id, admittedJourney: requestJourney });
          setValidatedSelection(selectionKey);
          if (locationRef.current.pathname !== snapshot.canonical_route) {
            navigate({
              pathname: snapshot.canonical_route,
              search: locationRef.current.search,
              hash: locationRef.current.hash,
            }, { replace: true, state: locationRef.current.state });
          }
        }
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          if (pinned !== undefined) {
            setPinFailure({ selectionKey, message: 'Exact transcript unavailable or not a member of this conversation.' });
            return;
          }
          setFallbackSnapshot({
            selectionKey,
            rowSlug: reference,
            aggregateResolutionUnavailable: !(error instanceof ApiResponseError && error.status === 404),
          });
        }
      });
    return () => { cancelled = true; };
  }, [exactEntry, invalidPin, location.pathname, navigate, pinned, reference, retryToken, selectionKey]);

  useEffect(() => {
    if (pinError || activeFallback?.aggregateResolutionUnavailable) journey.finish('failed');
    else if (activeFallback) journey.finish('canceled');
  }, [journey, pinError, activeFallback]);

  if (resolvedProduct && !activeFallback) {
    return <>
      {pinError && <main ref={journey.attach}><div role="alert">{pinError}</div></main>}
      <div ref={journey.attach} hidden={!!pinError || validatedSelection !== selectionKey} style={{ height: '100%' }}>
        <ProductConversationPage productId={resolvedProduct.id} journey={validatedSelection === selectionKey ? journey : resolvedProduct.admittedJourney} />
      </div>
    </>;
  }
  if (pinError) return <main ref={journey.attach}><div role="alert">{pinError}</div></main>;

  if (activeFallback) {
    return (
      <main ref={journey.attach} className="conversation-alias-fallback">
        {/* A 404 is an answer: the route is a row of its own, such as a sub-agent's. */}
        {activeFallback.aggregateResolutionUnavailable && (
          <div role="alert" className="conversation-alias-fallback__status">
            Conversation route unavailable.
            <button className="btn-secondary" type="button" onClick={() => { setFallbackSnapshot(null); setRetryToken((n) => n + 1); }}>Retry</button>
          </div>
        )}
        <EmbeddedConversationPage
          slug={activeFallback.rowSlug}
          suppressCanonicalization
          routePrefix="/c"
          mutationEnabled={!activeFallback.aggregateResolutionUnavailable}
          {...(activeFallback.aggregateResolutionUnavailable
            ? { aggregateLifecycleOpen: false }
            : {})}
        />
      </main>
    );
  }
  return <RouteFallback viewRef={journey.attach} />;
}

export function ConversationRouteRedirect() {
  const location = useLocation();
  const exactEntry = useMatch('/transcript') !== null;
  const selector = transcriptSelector(location.search);
  if (exactEntry && selector.kind !== 'transcript') {
    return <main><div role="alert">Invalid exact transcript reference.</div></main>;
  }
  const reference = exactEntry && selector.kind === 'transcript'
    ? selector.id
    : decodedRouteReference(location.pathname);
  return reference === undefined
    ? <main><div role="alert">Invalid conversation reference.</div></main>
    : <ProductConversationAliasRedirect reference={reference} />;
}

function App() {
  const [authState, setAuthState] = useState<AuthState>({ status: 'checking' });

  useEffect(() => {
    // Share pages are auth-exempt -- skip the check entirely so we don't
    // flash a login screen while the /api/auth/status round-trip resolves.
    if (window.location.pathname.startsWith('/s/')) {
      setAuthState({ status: 'authenticated' });
      return;
    }

    let cancelled = false;
    api.authStatus().then((result) => {
      if (cancelled) return;
      if (result.auth_required && window.isSecureContext === false) {
        setAuthState({ status: 'secure_context_required' });
      } else if (result.auth_required && !result.authenticated) {
        setAuthState({ status: 'login_required' });
      } else {
        setAuthState({ status: 'authenticated' });
      }
    }).catch(() => {
      // If we can't reach the server, show the app and let normal error
      // handling surface the connection issue
      if (!cancelled) setAuthState({ status: 'authenticated' });
    });
    return () => { cancelled = true; };
  }, []);

  const handleLoginSuccess = useCallback(() => {
    setAuthState({ status: 'authenticated' });
  }, []);

  if (authState.status === 'checking') {
    return <ThemeProvider>{null}</ThemeProvider>;
  }

  if (authState.status === 'secure_context_required') {
    return (
      <ThemeProvider>
        <main style={{ padding: '1.5rem' }}>
          <h1>Phoenix needs a secure connection</h1>
          <p>Open Phoenix over HTTPS to sign in. For local development, use a loopback address such as localhost.</p>
        </main>
      </ThemeProvider>
    );
  }

  if (authState.status === 'login_required') {
    return (
      <ThemeProvider>
        <Suspense fallback={<RouteFallback />}>
          <LoginPage onSuccess={handleLoginSuccess} />
        </Suspense>
      </ThemeProvider>
    );
  }

  return (
    <ThemeProvider>
      <DensityProvider>
        <BrowserRouter>
          <FocusScopeProvider>
            <ConversationProvider>
              <ChainProvider>
                <ConversationReadinessProvider>
                  <AppRoutes />
                </ConversationReadinessProvider>
              </ChainProvider>
            </ConversationProvider>
          </FocusScopeProvider>
        </BrowserRouter>
      </DensityProvider>
    </ThemeProvider>
  );
}

export default App;
