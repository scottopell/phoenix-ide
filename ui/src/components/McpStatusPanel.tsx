import { useState, useEffect, useCallback, useRef } from 'react';
import { api } from '../api';
import type { McpServerStatus } from '../api';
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

type Reauthorization =
  | { kind: 'idle' | 'starting' }
  | { kind: 'link'; link: NonNullable<ReturnType<typeof oauthLink>>; attemptId: string; receivedAt: number };

function McpReauthorization({ name, status, showError, refreshStatus }: {
  name: string;
  status: { canStart: boolean; attemptId: string | undefined; requestedAt: number } | undefined;
  showError: McpStatusPanelProps['showError'];
  refreshStatus: () => Promise<void>;
}) {
  const [state, setState] = useState<Reauthorization>({ kind: 'idle' });

  useEffect(() => {
    if (state.kind !== 'link') return;
    const timer = setTimeout(() => setState({ kind: 'idle' }), REAUTHORIZATION_WINDOW_MS);
    return () => clearTimeout(timer);
  }, [state]);

  // An older read can report no attempt, but a different receipt is not ours.
  if (state.kind === 'link' && status && status.attemptId !== state.attemptId
      && (status.attemptId !== undefined || status.requestedAt >= state.receivedAt)) {
    setState({ kind: 'idle' });
  }

  async function start() {
    if (!status?.canStart || state.kind !== 'idle') return;
    if (!window.confirm([
      `Use the intended provider account for ${name}. Phoenix cannot verify that it is the same account.`,
      'Phoenix keeps the current login until a replacement is ready, but the provider can revoke it even if you cancel. Phoenix cannot restore a revoked login.',
      'After a successful sign-in, the server reconnects and chats use the new login. Existing Ember, Coordinator, and broker pins to the old login stop working. Review them and pin the new login explicitly.',
    ].join('\n\n'))) return;

    setState({ kind: 'starting' });
    try {
      const result = await api.reauthorizeMcpServer(name);
      if ('error' in result) {
        setState({ kind: 'idle' });
        showError(`Cannot sign in again to ${name}: the provider's sign-in URL already specifies access scopes. Phoenix kept your current login.`, 8000);
        return;
      }
      const link = oauthLink(result.authorization_url);
      if (!link || typeof result.attempt_id !== 'string' || !result.attempt_id) throw new Error('Invalid MCP sign-in link');
      setState({ kind: 'link', link, attemptId: result.attempt_id, receivedAt: performance.now() });
      void refreshStatus();
    } catch {
      setState({ kind: 'idle' });
      showError(`Could not start sign-in for ${name}. Refresh status and try again.`, 5000);
    }
  }

  if (!status || (state.kind === 'idle' && !status.canStart)) return null;
  const confirmed = state.kind === 'link' && status.attemptId === state.attemptId
    && status.requestedAt >= state.receivedAt;
  return (
    <div className="mcp-reauthorize">
      {confirmed ? (
        <>
          <a href={state.link.href} target="_blank" rel="noopener noreferrer" className="mcp-oauth-link"
            aria-label={`Continue to provider for ${name} (opens in a new tab)`}>
            Continue to provider &rarr;
          </a>
          {state.link.loopback && <OAuthLoopbackWarning />}
        </>
      ) : (
        <button type="button" className="btn-secondary" disabled={state.kind !== 'idle'} onClick={start}
          aria-label={state.kind !== 'idle' ? `Starting sign-in for ${name}` : `Sign in again to ${name}`}>
          {state.kind !== 'idle' ? 'Starting sign-in…' : 'Sign in again'}
        </button>
      )}
    </div>
  );
}

export function McpStatusPanel({ showToast, showError, readOnly = false, management = false }: McpStatusPanelProps) {
  const [status, setStatus] = useState<StatusSnapshot>({ kind: 'loading' });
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

  const confirmReauthorization = useCallback(() => fetchStatus(true), [fetchStatus]);

  const handleRefresh = () => {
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
          {servers.map(server => (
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
                    {server.state === 'failed'
                      ? <span className="mcp-state-failed">failed</span>
                      : server.state === 'connecting' || server.state === 'recovering'
                        ? server.state
                      : server.state === 'unauthorized'
                        ? <span className="mcp-auth-needed">auth needed</span>
                        : `${management ? 'Connected · ' : ''}${server.tool_count} tool${server.tool_count !== 1 ? 's' : ''}`}
                  </span>
                </span>
              </button>
              {management && !readOnly && server.enabled && server.state === 'ready' && (
                <McpReauthorization name={server.name} showError={showError} refreshStatus={confirmReauthorization}
                  status={!reloading && status.kind === 'current'
                    ? { canStart: server.can_reauthorize === true, attemptId: server.ready_reauthorization_attempt_id, requestedAt: status.requestedAt }
                    : undefined} />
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
          ))}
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
