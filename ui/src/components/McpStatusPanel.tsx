import { useState, useEffect, useCallback, useRef, useId, type SetStateAction } from 'react';
import { api } from '../api';
import type { McpReauthorizationResult, McpServerStatus, RemovableGmailDesktopGrant } from '../api';
import { GroundingSection, GroundingState } from './GroundingPanel';
import { summarizeMcpStatus } from './groundingSummaries';
import './McpStatusPanel.css';
const connectionPending = (server: McpServerStatus) => server.state === 'connecting' || server.state === 'recovering';
const noServers: McpServerStatus[] = [];

type StatusSnapshot =
  | { kind: 'loading' | 'unavailable' }
  | { kind: 'current'; servers: McpServerStatus[]; requestedAt: number }
  | { kind: 'refreshing' | 'stale'; servers: McpServerStatus[] };

function revalidateStatus(previous: StatusSnapshot): StatusSnapshot {
  return 'servers' in previous ? { kind: 'refreshing', servers: previous.servers } : { kind: 'loading' };
}

function markStatusStale(previous: StatusSnapshot): StatusSnapshot {
  return 'servers' in previous ? { kind: 'stale', servers: previous.servers } : { kind: 'unavailable' };
}

function webUrl(value: string) {
  try {
    const url = new URL(value);
    return (url.protocol === 'https:' || url.protocol === 'http:') && !url.username && !url.password ? url : undefined;
  } catch {
    return undefined;
  }
}

function oauthLink(value: unknown) {
  if (typeof value !== 'string') return undefined;
  const url = webUrl(value);
  if (!url) return undefined;
  const callback = webUrl(url.searchParams.get('redirect_uri') ?? '');
  const host = callback?.hostname;
  return {
    href: url.href,
    provider: url.hostname,
    loopback: host === 'localhost' || host === 'localhost.' || host === '[::1]' || /^127(?:\.\d+){3}$/.test(host ?? ''),
  };
}

function OAuthLoopbackWarning() {
  return (
    <div className="mcp-oauth-warning">
      Sign in from a browser on the computer running Phoenix. This callback uses loopback;
      on a phone or another computer, localhost points to that device instead.
    </div>
  );
}

function connectionDetail(server: McpServerStatus, management: boolean): string {
  if (!management && server.last_error != null) return server.last_error;
  if (server.state === 'failed') {
    return management
      ? 'Could not connect. Check the MCP configuration on the Phoenix host, then reload configuration to retry.'
      : 'connection failed';
  }
  return server.state === 'recovering' ? 'Retrying the connection automatically…' : 'Connecting automatically…';
}

interface McpStatusPanelProps {
  /** Success / info path. Renders with the success / info styling
   *  (whatever the parent wires into this prop). */
  showToast: (message: string, duration?: number) => void;
  /** Failure path — renders with red `error` styling so the user
   *  can tell at a glance that something went wrong, vs the green
   *  status path. REQ-NOTIF-002 (specs/notifications/). */
  showError: (message: string, duration?: number) => void;
  readOnly?: boolean;
  management?: boolean;
}

const REAUTHORIZATION_WINDOW_MS = 25 * 60 * 1000;

type ResultCheck =
  | { kind: 'waiting'; since: number; retrying?: true }
  | { kind: 'checking'; request: symbol; retrying?: true; recheckSince?: number }
  | { kind: 'settled'; result: Exclude<McpReauthorizationResult, 'unverified'> };

function recheckResult(previous: Reauthorization, since: number): Reauthorization {
  if (previous.kind !== 'result' || (previous.check.kind === 'settled' && previous.check.result === 'superseded')) return previous;
  return previous.check.kind === 'checking'
    ? { ...previous, check: { ...previous.check, recheckSince: since } }
    : { ...previous, check: { kind: 'waiting', since } };
}

type Reauthorization =
  | { kind: 'idle' | 'ended' }
  | { kind: 'starting' }
  | { kind: 'confirming'; predecessor: string | undefined; addsGmailPermissions: boolean }
  | { kind: 'failed'; message: string }
  | { kind: 'result'; attemptId: string; receivedAt: number; check: ResultCheck }
  | { kind: 'link'; link: NonNullable<ReturnType<typeof oauthLink>>; attemptId: string; receivedAt: number; opened: boolean };

type SignInStatus =
  | { kind: 'current'; serving: boolean; canStart: boolean; loginExpired: boolean; predecessor: string | undefined; addsGmailPermissions: boolean; attemptId: string | undefined; requestedAt: number }
  | { kind: 'checking' | 'stale'; needsCheck: boolean };

function McpReauthorization({ name, status, refreshStatus, manualRefreshAt, showError }: {
  name: string;
  status: SignInStatus;
  refreshStatus: () => void;
  manualRefreshAt: number | undefined;
  showError: McpStatusPanelProps['showError'];
}) {
  const [row, setRow] = useState<{ state: Reauthorization; observedManualRefresh: number | undefined }>(
    { state: { kind: 'idle' }, observedManualRefresh: manualRefreshAt },
  );
  const { state } = row;
  const setState = useCallback((update: SetStateAction<Reauthorization>) => {
    setRow(previous => {
      const next = typeof update === 'function' ? update(previous.state) : update;
      return next === previous.state ? previous : { ...previous, state: next };
    });
  }, []);
  const confirmationDetails = useId();
  const confirmation = useRef<HTMLDivElement>(null);
  const signInButton = useRef<HTMLButtonElement>(null);
  const stepMessage = useRef<HTMLDivElement>(null);
  const focusStep = useRef(false);
  const returnFocus = useRef(false);
  const asking = state.kind === 'confirming';
  const [observedPending, setObservedPending] = useState(false);
  const current = status.kind === 'current' ? status : undefined;
  const canStart = current?.canStart === true && current.attemptId === undefined;
  const confirmationMatches = asking && canStart && current.predecessor === state.predecessor
    && current.addsGmailPermissions === state.addsGmailPermissions;

  useEffect(() => {
    if (asking) confirmation.current?.focus();
    else if (returnFocus.current) {
      returnFocus.current = false;
      signInButton.current?.focus();
    }
  }, [asking]);

  useEffect(() => {
    if (asking || !focusStep.current) return;
    focusStep.current = false;
    const active = document.activeElement;
    const next = stepMessage.current;
    if (active === document.body || active === next?.parentElement) next?.focus();
  });

  const linkAttempt = state.kind === 'link' ? state.attemptId : undefined;
  const tracking = state.kind === 'link' || state.kind === 'result';
  const checkingAttempt = state.kind === 'result' && state.check.kind === 'checking' ? state.attemptId : undefined;
  const lookup = state.kind === 'result' && state.check.kind === 'checking' ? state.check.request : undefined;
  const result = state.kind !== 'result' ? undefined : state.check.kind === 'settled' ? state.check.result
    : state.check.retrying ? 'unverified' : undefined;
  const differentAttempt = state.kind === 'result' && current?.attemptId !== undefined
    && current.requestedAt >= state.receivedAt && current.attemptId !== state.attemptId;

  useEffect(() => {
    if (linkAttempt === undefined) return;
    const timer = setTimeout(() => {
      const since = performance.now();
      setState(previous => previous.kind === 'link' && previous.attemptId === linkAttempt
        ? { kind: 'result', attemptId: linkAttempt, receivedAt: previous.receivedAt, check: { kind: 'waiting', since } }
        : previous);
      refreshStatus();
    }, REAUTHORIZATION_WINDOW_MS);
    return () => clearTimeout(timer);
  }, [linkAttempt, refreshStatus, setState]);

  useEffect(() => {
    if (!tracking) return;
    const returned = () => {
      // Refresh only this page's attempt. A new tab has neither the link nor its selector.
      const since = performance.now();
      setState(previous => recheckResult(previous, since));
      refreshStatus();
    };
    const visible = () => { if (!document.hidden) returned(); };
    window.addEventListener('focus', returned);
    document.addEventListener('visibilitychange', visible);
    return () => {
      window.removeEventListener('focus', returned);
      document.removeEventListener('visibilitychange', visible);
    };
  }, [refreshStatus, setState, tracking]);

  useEffect(() => {
    if (checkingAttempt === undefined || lookup === undefined) return;
    let active = true;
    const record = (result: McpReauthorizationResult) => {
      if (!active) return;
      const check: ResultCheck = result === 'unverified'
        ? { kind: 'waiting', since: performance.now(), retrying: true }
        : { kind: 'settled', result };
      setState(previous => {
        if (previous.kind !== 'result' || previous.attemptId !== checkingAttempt
            || previous.check.kind !== 'checking' || previous.check.request !== lookup) return previous;
        return { ...previous, check: previous.check.recheckSince === undefined
          ? check : { kind: 'waiting', since: previous.check.recheckSince } };
      });
    };
    void api.getMcpReauthorizationResult(name, checkingAttempt).then(record, () => record('unverified'));
    return () => { active = false; };
  }, [checkingAttempt, lookup, name, setState]);

  if (manualRefreshAt !== row.observedManualRefresh) {
    setRow(previous => ({
      observedManualRefresh: manualRefreshAt,
      state: manualRefreshAt === undefined ? previous.state : recheckResult(previous.state, manualRefreshAt),
    }));
  }

  if (current) {
    const pending = current.attemptId !== undefined;
    if (observedPending !== pending) {
      setObservedPending(pending);
      if (!pending && (state.kind === 'idle' || state.kind === 'failed')) setState({ kind: 'ended' });
    }
  }
  if ((asking && current && !confirmationMatches) || (state.kind === 'starting' && current && !current.serving)) {
    setState({ kind: 'idle' });
  }

  // Only reads started after the POST response can confirm or rule out its attempt.
  if (state.kind === 'link' && status.kind === 'current' && status.attemptId !== state.attemptId
      && status.requestedAt >= state.receivedAt) {
    setState({ kind: 'result', attemptId: state.attemptId, receivedAt: state.receivedAt,
      check: status.attemptId === undefined ? { kind: 'checking', request: Symbol() } : { kind: 'settled', result: 'superseded' } });
  }
  if (state.kind === 'result') {
    if (differentAttempt && result !== 'superseded') {
      setState({ ...state, check: { kind: 'settled', result: 'superseded' } });
    } else if (state.check.kind === 'waiting' && current && current.attemptId === undefined
        && current.requestedAt > state.check.since) {
      setState({ ...state, check: { kind: 'checking', request: Symbol(), ...(state.check.retrying && { retrying: true }) } });
    }
  }

  async function start(event: React.MouseEvent<HTMLButtonElement>) {
    if (!confirmationMatches) return;
    const predecessor = state.predecessor;

    focusStep.current = document.activeElement === event.currentTarget;
    const starting = { kind: 'starting' } as const;
    setState(starting);
    const finish = (outcome: Reauthorization) => setState(previous => previous === starting ? outcome : previous);
    try {
      const result = predecessor === undefined
        ? await api.reauthorizeMcpServer(name)
        : await api.reauthorizeMcpServer(name, predecessor, state.addsGmailPermissions ? true : undefined);
      if ('error' in result) {
        if (result.error === 'no_supported_legacy_request') {
          const message = 'This connector did not provide a supported sign-in request within your saved permissions. No new login was saved. Ask the connector administrator to confirm which permissions this connection can request.';
          finish({ kind: 'failed', message });
          showError(`Couldn’t prepare sign-in for ${name}: no supported permissions request.`, 8000);
          return;
        }
        finish({ kind: 'failed', message: 'The provider’s sign-in link already specifies access scopes. Phoenix didn’t replace your login.' });
        showError(`Couldn’t start sign-in for ${name}: the provider’s link already specifies access scopes.`, 8000);
        return;
      }
      const link = oauthLink(result.authorization_url);
      if (!link || typeof result.attempt_id !== 'string' || !result.attempt_id) throw new Error('Invalid MCP sign-in link');
      finish({ kind: 'link', link, attemptId: result.attempt_id, receivedAt: performance.now(), opened: false });
      refreshStatus();
    } catch {
      finish({ kind: 'failed', message: 'Check whether a sign-in is already pending.' });
      showError(`Couldn’t get a sign-in link for ${name}.`, 5000);
      refreshStatus();
    }
  }

  if (asking) {
    const describedBy = `${confirmationDetails}-step${state.addsGmailPermissions ? ` ${confirmationDetails}-permissions` : ''} ${confirmationDetails}-risks`;
    return (
      <div className="mcp-reauthorize mcp-reauthorize-notice" role="group" ref={confirmation} tabIndex={-1}
        aria-label={`Prepare sign-in for ${name}`} aria-describedby={describedBy}>
        <div className="mcp-reauthorize-message" id={`${confirmationDetails}-step`}>
          This only prepares a link. You’ll sign in on the provider’s site.
        </div>
        {state.addsGmailPermissions && (
          <p className="mcp-reauthorize-details" id={`${confirmationDetails}-permissions`}>
            This replacement requests two additional Gmail permissions: modify Gmail messages, including changing their
            labels, and read Gmail filter settings.
          </p>
        )}
        <p className="mcp-reauthorize-details" id={`${confirmationDetails}-risks`}>
          {state.predecessor !== undefined ? (
            <>This replaces the login ordinary conversations use for {name}. Choose the intended account at the provider;
              Phoenix can’t compare the old and new accounts. The provider may revoke the old login during consent, even
              if you cancel. Existing approvals will not follow the new login. Review and approve access again.</>
          ) : (
            <>Use the intended account; Phoenix can’t verify it’s the same one. The provider may revoke your current login even
              if you cancel, and Phoenix can’t restore it. If you finish signing in, existing approvals for the old login stop
              working. Review and approve access again.</>
          )}
        </p>
        <div className="mcp-reauthorize-actions">
          {status.kind === 'stale' ? (
            <button type="button" className="btn-secondary" onClick={event => {
              if (document.activeElement === event.currentTarget) {
                focusStep.current = true;
                confirmation.current?.focus();
              }
              refreshStatus();
            }}>Check sign-in status</button>
          ) : (
            <button type="button" className="btn-primary" disabled={!confirmationMatches} onClick={start}>{state.predecessor === undefined ? 'Prepare sign-in link' : 'Prepare replacement link'}</button>
          )}
          <button type="button" className="btn-secondary" onClick={() => {
            focusStep.current = false;
            returnFocus.current = true;
            setState({ kind: 'idle' });
          }}>Cancel</button>
        </div>
      </div>
    );
  }

  const confirming = state.kind === 'link' && current !== undefined && current.requestedAt < state.receivedAt;
  const confirmed = state.kind === 'link' && current !== undefined && !confirming && current.attemptId === state.attemptId;
  let message: string | undefined;
  let action: 'start' | 'check' | 'continue' | undefined;
  let approvals: 'separate' | 'management' | undefined;
  if (state.kind === 'starting') {
    message = 'Preparing the sign-in link…';
  } else if (confirmed) {
    message = state.opened ? `Finish in the ${state.link.provider} tab, then return here.` : 'Finish signing in with the intended account.';
    action = 'continue';
  } else if (state.kind === 'link') {
    if (status.kind === 'stale') {
      message = 'Couldn’t check this sign-in. Check status to recover the link.';
      action = 'check';
    } else {
      message = 'Checking the sign-in link…';
    }
  } else if (state.kind === 'result') {
    if (differentAttempt || result === 'superseded') {
      message = 'This sign-in was superseded. If a newer sign-in is pending, finish it in its original tab.';
    } else if (status.kind !== 'current') {
      message = status.kind === 'checking' ? 'Checking the sign-in result…' : 'Couldn’t verify this sign-in. Check status again.';
    } else if (current?.attemptId === state.attemptId) {
      message = 'Sign-in is still pending, but this tab no longer has a usable link.';
    } else {
      switch (result) {
        case 'saved':
          message = 'Sign-in complete. Phoenix saved the new login.';
          approvals = 'separate';
          break;
        case 'saved_reconnecting':
          message = current?.serving ? 'Sign-in complete. Phoenix saved the new login.'
            : 'Sign-in complete. Phoenix saved the new login, but the connection is not ready yet.';
          approvals = 'separate';
          break;
        case 'saved_management':
          message = 'Gmail sign-in complete. Phoenix saved the new login, but it has not enabled its tools.';
          approvals = 'management';
          break;
        case 'failed':
          message = 'Sign-in failed. Phoenix did not save a new login.';
          break;
        case 'canceled':
          message = 'Sign-in was canceled or expired. Phoenix did not save a new login.';
          break;
        case 'unverified':
          message = 'Phoenix couldn’t verify this sign-in result. Check the provider tab for details.';
          break;
        default:
          message = 'Checking the sign-in result…';
      }
    }
    if (canStart && result !== undefined && (!approvals || current?.loginExpired)) action = 'start';
    else if (!approvals && (status.kind === 'stale' || current?.attemptId !== undefined || result === 'unverified')) action = 'check';
  } else if (current?.attemptId !== undefined) {
    message = 'Sign-in is pending. This tab doesn’t have the sign-in link. Finish in the original tab, or wait for this request to expire (about 25 minutes).';
    action = 'check';
  } else if (status.kind !== 'current' && status.needsCheck) {
    message = status.kind === 'checking' ? 'Checking sign-in status…' : 'Couldn’t check this sign-in. Check status again.';
    action = status.kind === 'stale' ? 'check' : undefined;
  } else if (state.kind === 'failed') {
    message = state.message;
    action = 'check';
  } else if (state.kind === 'ended') {
    if (!current) {
      message = status.kind === 'checking' ? 'Checking sign-in status…' : 'Couldn’t check this sign-in. Check status again.';
      action = status.kind === 'stale' ? 'check' : undefined;
    } else {
      message = 'Phoenix couldn’t verify that sign-in in this tab. Check the provider tab for details.';
      action = canStart ? 'start' : undefined;
    }
  } else if (canStart) {
    if (current.loginExpired) message = 'The saved login expired. Sign in again to replace it.';
    action = 'start';
  }

  if (!message && !action) return null;
  return (
    <div className={`mcp-reauthorize${message ? ' mcp-reauthorize-notice' : ''}`}>
      {message && <div role="status" className="mcp-reauthorize-message" ref={stepMessage} tabIndex={-1}>
        {approvals && <span className="mcp-reauthorize-saved" aria-hidden="true">✓ </span>}{message}
      </div>}
      {approvals && <p className="mcp-reauthorize-details">
        {approvals === 'management' ? 'Review and update the trusted Gmail tool selection before using these tools. '
          : 'Review any separate tool approvals you still need; approvals for the old login do not transfer. '}
        <a href="#mcp-local-tool-access">Check local tool access</a>
      </p>}
      {action === 'continue' && state.kind === 'link' && (
        <>
          <a href={state.link.href} target="_blank" rel="noopener noreferrer" className={state.opened ? 'btn-secondary' : 'btn-primary'}
            onClick={() => setState({ ...state, opened: true })}
            aria-label={`${state.opened ? 'Reopen' : 'Continue to'} ${state.link.provider} for ${name} (opens in a new tab)`}>
            {state.opened ? 'Reopen' : 'Continue to'} {state.link.provider} &rarr;
          </a>
          {state.link.loopback && <OAuthLoopbackWarning />}
        </>
      )}
      {(action === 'check' || (confirmed && state.opened) || (action === 'start' && state.kind === 'result' && result === 'unverified')) && <button type="button" className="btn-secondary" onClick={event => {
        if (document.activeElement === event.currentTarget) stepMessage.current?.focus();
        if (state.kind === 'failed' && canStart) setState({ kind: 'ended' });
        const since = performance.now();
        if (state.kind === 'result') setState(previous => recheckResult(previous, since));
        refreshStatus();
      }}>Check sign-in status</button>}
      {action === 'start' && current && <button type="button" className="btn-secondary" ref={signInButton} onClick={() => { setState({
        kind: 'confirming', predecessor: current.predecessor, addsGmailPermissions: current.addsGmailPermissions,
      }); }} aria-label={`Sign in again to ${name}`}>Sign in again</button>}
    </div>
  );
}

export function McpStatusPanel({ showToast, showError, readOnly = false, management = false }: McpStatusPanelProps) {
  const [status, setStatus] = useState<StatusSnapshot>({ kind: 'loading' });
  const [manualRefreshAt, setManualRefreshAt] = useState<number>();
  const [expanded, setExpanded] = useState(false);
  const [expandedServers, setExpandedServers] = useState<Set<string>>(new Set());
  const [reloading, setReloading] = useState(false);
  const [togglingServers, setTogglingServers] = useState<Set<string>>(new Set());
  const statusRequest = useRef<Promise<void> | null>(null);
  const retryPoll = useRef<{ until: number; awaiting: Map<string, 'ready' | 'removed'> } | null>(null);
  const servers = 'servers' in status ? status.servers : noServers;

  const fetchStatus = useCallback((supersede = false) => {
    if (!supersede && statusRequest.current) return statusRequest.current;
    const requestedAt = performance.now();
    const request = api.getMcpStatus().then(
      servers => {
        if (statusRequest.current === request) setStatus({ kind: 'current', servers, requestedAt });
      },
      () => {
        if (statusRequest.current === request) {
          setStatus(markStatusStale);
        }
      },
    ).finally(() => {
      if (statusRequest.current === request) statusRequest.current = null;
    });
    statusRequest.current = request;
    return request;
  }, []);

  useEffect(() => {
    void fetchStatus();
    return () => { statusRequest.current = null; };
  }, [fetchStatus]);

  const retry = retryPoll.current;
  const waitingForReload = retry && Date.now() < retry.until && [...retry.awaiting].some(([name, outcome]) => {
    const server = servers.find(s => s.name === name);
    return outcome === 'removed' ? Boolean(server) : server?.state !== 'ready';
  });
  const shouldPoll = status.kind !== 'current' || management || expanded || waitingForReload || servers.length === 0
    || servers.some(server => server.pending_oauth_url || connectionPending(server));

  useEffect(() => {
    if (!shouldPoll && !reloading) return;
    const interval = setInterval(() => { void fetchStatus(); }, 3000);
    return () => clearInterval(interval);
  }, [fetchStatus, shouldPoll, reloading]);

  const checkReauthorization = useCallback(() => {
    setStatus(revalidateStatus);
    void fetchStatus(true);
  }, [fetchStatus]);

  const handleRefresh = () => {
    setManualRefreshAt(performance.now());
    setStatus(revalidateStatus);
    void fetchStatus(true);
  };

  const handleReload = useCallback(async () => {
    if (readOnly || reloading) return;
    setReloading(true);
    statusRequest.current = null;
    setStatus(revalidateStatus);
    retryPoll.current = null;
    try {
      const result = await api.reloadMcp();
      retryPoll.current = { until: Date.now() + 300_000, awaiting: new Map([
        ...[...result.added, ...result.restarted].map(name => [name, 'ready'] as const),
        ...result.failed.map(f => [f.server, f.action === 'remove' ? 'removed' : 'ready'] as const),
      ]) };
      const parts: string[] = [];
      if (result.added.length > 0) parts.push(`+${result.added.length} added`);
      if (result.removed.length > 0) parts.push(`-${result.removed.length} removed`);
      if (result.restarted.length > 0) parts.push(`↻${result.restarted.length} restarted`);
      if (result.failed.length > 0) parts.push(`!${result.failed.length} failed`);
      if (result.unchanged.length > 0) parts.push(`${result.unchanged.length} unchanged`);
      const message = `MCP reload: ${parts.join(', ') || 'no servers'}`;
      const [firstFailure] = result.failed;
      if (firstFailure) {
        showError(`${message} (${firstFailure.server} ${firstFailure.action} failed)`, 5000);
      } else {
        showToast(message, 3000);
      }
    } catch (error) {
      showError(!management && error instanceof Error ? error.message : 'Failed to reload MCP configuration. Check the MCP configuration and Phoenix logs on the host, then try again.', 5000);
    } finally {
      setStatus(revalidateStatus);
      setReloading(false);
      void fetchStatus(true);
    }
  }, [readOnly, reloading, management, fetchStatus, showToast, showError]);

  const handleToggleEnabled = useCallback(async (serverName: string, currentlyEnabled: boolean) => {
    if (readOnly) return;
    setTogglingServers(prev => new Set(prev).add(serverName));
    try {
      if (currentlyEnabled) {
        await api.disableMcpServer(serverName);
      } else {
        await api.enableMcpServer(serverName);
      }
      await fetchStatus(true);
      showToast(`${serverName}: ${currentlyEnabled ? 'disabled' : 'enabled'}`, 2000);
    } catch {
      showError(`Failed to ${currentlyEnabled ? 'disable' : 'enable'} ${serverName}`, 3000);
    } finally {
      setTogglingServers(prev => {
        const next = new Set(prev);
        next.delete(serverName);
        return next;
      });
    }
  }, [readOnly, fetchStatus, showToast, showError]);

  const removeSavedDesktopGrant = async (name: string, grant: RemovableGmailDesktopGrant) => {
    const blocked = grant.kind === 'blocked_legacy';
    const label = blocked ? 'blocked legacy Gmail login' : 'saved Gmail management login';
    if (!window.confirm(`Remove the ${label} for ${name} from Phoenix? This does not revoke access at Google.`)) return;
    setStatus(revalidateStatus);
    try {
      await api.removeSavedGmailDesktopGrant(name, grant);
      showToast(blocked ? 'Removed the blocked login. Reload configuration, then sign in again if this server is enabled.'
        : 'Removed the saved Gmail management login.', 5000);
    } catch {
      showError('Could not remove the saved Gmail login. Check the current status and try again.', 5000);
    } finally {
      void fetchStatus(true);
    }
  };

  const toggleServer = useCallback((name: string) => {
    setExpandedServers(prev => {
      const next = new Set(prev);
      if (next.has(name)) {
        next.delete(name);
      } else {
        next.add(name);
      }
      return next;
    });
  }, []);

  const summary = summarizeMcpStatus(servers);
  const pendingOAuth = servers.filter(s => s.state === 'unauthorized');
  const failedServers = servers.filter(s => s.state === 'failed');
  const canToggle = !readOnly && !reloading && status.kind === 'current';

  const summaryLabel = reloading ? 'reloading configuration…' : status.kind === 'loading' ? 'loading…'
    : status.kind === 'refreshing' ? 'refreshing status…' : status.kind === 'unavailable' ? 'status unavailable' : status.kind === 'stale' ? 'status may be out of date'
    : management ? `${summary.ready} connected · ${summary.pendingOAuth} need sign-in · ${summary.failed} failed` : summary.label;

  const content = (
    <div className={`mcp-panel${expanded || management ? ' is-expanded' : ''}`}>
      {!reloading && status.kind === 'loading' && <GroundingState tone="loading">Loading MCP status…</GroundingState>}
      {!reloading && status.kind === 'refreshing' && <GroundingState tone="loading">Refreshing MCP status. Showing the last known connection status.</GroundingState>}
      {!reloading && status.kind === 'unavailable' && <GroundingState tone="error">Could not load MCP status. Try refreshing.</GroundingState>}
      {!reloading && status.kind === 'stale' && <GroundingState tone="attention">Could not refresh MCP status. Showing the last known connection status.</GroundingState>}
      {!reloading && status.kind === 'current' && pendingOAuth.map(server => {
        const link = oauthLink(server.pending_oauth_url);
        return (
          <div key={server.name} className="mcp-oauth-banner">
            <div className="mcp-banner-head">
              <span className="mcp-oauth-label">Auth required</span>
              <span className="mcp-banner-name">{server.name}</span>
              {readOnly ? (
                <span className="mcp-oauth-link">Sign-in required</span>
              ) : link ? (
                <a href={link.href} target="_blank" rel="noopener noreferrer" className="mcp-oauth-link"
                  aria-label={`Sign in to ${server.name} (opens in a new tab)`}>
                  Sign in &rarr;
                </a>
              ) : null}
            </div>
            {!readOnly && !link && <div className="mcp-oauth-warning">No sign-in link is available. Refresh status to check again.</div>}
            {link?.loopback && <OAuthLoopbackWarning />}
            {server.auth_redirect_warning && <div className="mcp-oauth-warning">{server.auth_redirect_warning}</div>}
          </div>
        );
      })}
      {!reloading && status.kind === 'current' && failedServers.map(s => (
        <div key={s.name} className="mcp-error-banner">
          <div className="mcp-banner-head">
            <span className="mcp-error-label">Failed</span>
            <span className="mcp-banner-name">{s.name}</span>
          </div>
          <div className="mcp-error-text">
            {connectionDetail(s, management)}
          </div>
        </div>
      ))}
      {servers.length === 0 ? (
        status.kind === 'current' && !reloading && <GroundingState>{management
          ? 'No MCP servers reported. If you expect a server, reload configuration or check the MCP configuration on the Phoenix host.'
          : 'No MCP servers connected for this conversation.'}</GroundingState>
      ) : (
        <div className="mcp-panel-body">
          {servers.map(server => {
            const savedDesktopGrant = server.saved_desktop_grant;
            const blockedLegacy = savedDesktopGrant?.kind === 'blocked_legacy';
            const removalLabel = blockedLegacy ? 'Remove blocked legacy Gmail login' : 'Remove saved Gmail management login';
            return (
            <div key={server.name} className={`mcp-server-item ${!server.enabled ? 'mcp-server-disabled' : ''}`}>
              <button
                className="mcp-server-header"
                onClick={() => toggleServer(server.name)}
                aria-expanded={expandedServers.has(server.name)}
              >
                <span className={`mcp-server-chevron ${expandedServers.has(server.name) ? 'expanded' : ''}`}>
                  &#9654;
                </span>
                <span className={`mcp-server-name ${!server.enabled ? 'mcp-name-disabled' : ''}`}>
                  {server.name}
                </span>
                {management ? (
                  <span className="mcp-server-meta">Server {server.enabled ? 'enabled' : 'disabled'}</span>
                ) : <span
                  className={`mcp-server-toggle ${server.enabled ? 'on' : 'off'} ${togglingServers.has(server.name) ? 'toggling' : ''}`}
                  role={readOnly ? undefined : 'button'}
                  tabIndex={readOnly ? undefined : 0}
                  aria-disabled={readOnly ? undefined : !canToggle || togglingServers.has(server.name)}
                  title={readOnly ? (server.enabled ? 'Enabled' : 'Disabled') : (server.enabled ? 'Disable server' : 'Enable server')}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (canToggle && !togglingServers.has(server.name)) {
                      handleToggleEnabled(server.name, server.enabled);
                    }
                  }}
                  onKeyDown={(e) => {
                    if (canToggle && (e.key === 'Enter' || e.key === ' ') && !togglingServers.has(server.name)) {
                      e.stopPropagation();
                      handleToggleEnabled(server.name, server.enabled);
                    }
                  }}
                >
                  {server.enabled ? '\u25CF' : '\u25CB'}
                </span>}
                <span className="mcp-server-substatus">
                  <span className="mcp-server-meta">
                    {server.transport}{server.auth !== 'none' ? ` \u00B7 ${server.auth}` : ''}
                  </span>
                  <span className="mcp-server-state">
                    {blockedLegacy ? 'Blocked legacy Gmail login · not serving'
                      : server.state === 'dormant' ? 'Saved Gmail management login · not serving'
                      : server.state === 'failed'
                      ? <span className="mcp-state-failed">failed</span>
                      : server.state === 'connecting' || server.state === 'recovering'
                        ? server.state
                      : server.state === 'unauthorized'
                        ? <span className="mcp-auth-needed">auth needed</span>
                        : `${management ? 'Connected · ' : ''}${server.tool_count} tool${server.tool_count !== 1 ? 's' : ''}`}
                  </span>
                </span>
              </button>
              {management && !readOnly && (
                <McpReauthorization name={server.name} refreshStatus={checkReauthorization} manualRefreshAt={manualRefreshAt} showError={showError}
                  status={!reloading && status.kind === 'current'
                    ? server.ready_reauthorization_status === 'unavailable'
                      ? { kind: 'stale', needsCheck: true }
                      : {
                        kind: 'current',
                        serving: server.enabled && server.state === 'ready',
                        canStart: server.enabled && server.state === 'ready' && server.can_reauthorize === true,
                        loginExpired: server.reauthorization_login_expired === true,
                        predecessor: server.replacement_predecessor,
                        addsGmailPermissions: server.reauthorization_adds_gmail_permissions === true,
                        attemptId: server.ready_reauthorization_attempt_id,
                        requestedAt: status.requestedAt,
                      }
                    : { kind: status.kind === 'stale' ? 'stale' : 'checking', needsCheck: server.ready_reauthorization_attempt_id !== undefined || server.ready_reauthorization_status === 'unavailable' }} />
              )}
              {management && !readOnly && canToggle && savedDesktopGrant && (
                <div className="mcp-reauthorize">
                  <button type="button" className="btn-secondary"
                    aria-label={`${removalLabel} for ${server.name}`}
                    onClick={() => { void removeSavedDesktopGrant(server.name, savedDesktopGrant); }}>
                    {removalLabel}
                  </button>
                </div>
              )}
              {expandedServers.has(server.name) && (
                server.state === 'failed' || server.state === 'connecting' || server.state === 'recovering' ? (
                  <div className="mcp-server-error">{connectionDetail(server, management)}
                    {server.next_retry_at != null && <div>Next retry: {new Date(server.next_retry_at * 1000).toLocaleTimeString()}</div>}
                  </div>
                ) : (
                  <div className="mcp-tool-list">
                    {server.tools.map(tool => (
                      <span key={tool} className={`mcp-tool-name ${!server.enabled ? 'mcp-tool-disabled' : ''}`}>{tool}</span>
                    ))}
                  </div>
                )
              )}
            </div>
            );
          })}
        </div>
      )}
    </div>
  );

  if (management) return (
    <section className="mcp-management-panel" aria-label="Configured MCP servers">
      <div className="mcp-management-actions">
        <button type="button" className="btn-secondary" onClick={handleRefresh}>Refresh status</button>
        {!readOnly && <button type="button" className="btn-secondary" disabled={reloading} onClick={handleReload}>Reload configuration</button>}
        <span className="mcp-server-meta" role="status">{summaryLabel}</span>
      </div>
      {content}
    </section>
  );

  return (
    <GroundingSection icon="◆" title="MCP" summary={summaryLabel} count={summary.enabledReady}
      expanded={expanded} attention={summary.attention} onToggle={() => {
        if (!expanded && !reloading) void fetchStatus();
        setExpanded(!expanded);
      }}
      action={!readOnly ? (
        <button type="button" className={`mcp-panel-reload ${reloading ? 'reloading' : ''}`}
          disabled={reloading} onClick={handleReload} title="Reload MCP servers" aria-label="Reload MCP servers">
          &#8635;
        </button>
      ) : null}>
      {content}
    </GroundingSection>
  );
}
