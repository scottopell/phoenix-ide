import { Suspense, lazy, useState } from 'react';
import type { ModelsResponse } from '../api';
import { useAutoAuth } from '../hooks';

const CredentialHelperPanel = lazy(() =>
  import('./CredentialHelperPanel').then(m => ({ default: m.CredentialHelperPanel }))
);

const CodexLoginPanel = lazy(() =>
  import('./CodexLoginPanel').then(m => ({ default: m.CodexLoginPanel }))
);

interface LlmStatusBannerProps {
  models: ModelsResponse | null;
  selectedPlan?: string | null;
}

export function LlmStatusBanner({ models, selectedPlan }: LlmStatusBannerProps) {
  const plan = models?.access_plans?.find(({ name }) => name === selectedPlan);
  const credentialStatus = models?.access_plans === undefined ? models?.credential_status ?? null
    : plan?.auth_kind === 'helper' ? plan.credential_status : null;
  const { showAuthPanel, setShowAuthPanel } = useAutoAuth(credentialStatus);
  const [showCodexPanel, setShowCodexPanel] = useState(false);

  if (!models) return null;

  if (!models.llm_configured) {
    if (showCodexPanel) {
      return (
        <Suspense fallback={<div className="llm-status-banner llm-status-banner--unconfigured">Loading…</div>}>
          <div className="llm-status-banner llm-status-banner--unconfigured llm-status-banner--expanded">
            <div className="llm-status-banner__panel-header">
              <strong>Sign in with Codex</strong>
            </div>
            <CodexLoginPanel onDismiss={() => setShowCodexPanel(false)} />
          </div>
        </Suspense>
      );
    }
    return (
      <div className="llm-status-banner llm-status-banner--unconfigured">
        <span className="llm-status-banner__icon">!</span>
        <span className="llm-status-banner__text">
          No LLM configured.{' '}
          <button
            type="button"
            className="llm-status-banner__action"
            onClick={() => setShowCodexPanel(true)}
            title="Open Codex sign-in panel"
          >
            Sign in with Codex
          </button>
          {', '}configure <code>[llm]</code> in <code>~/.config/phoenix-ide/config.toml</code>, or set API keys and restart.
        </span>
      </div>
    );
  }

  if (credentialStatus === 'required' || credentialStatus === 'running' || credentialStatus === 'failed') {
    if (!showAuthPanel) {
      return (
        <div className="llm-status-banner">
          <button type="button" className="llm-status-banner__action" onClick={() => setShowAuthPanel(true)}>
            {plan ? `Sign in to ${plan.name}` : 'Run sign-in helper'}
          </button>
        </div>
      );
    }
    return (
      <Suspense fallback={null}>
        <CredentialHelperPanel
          active
          plan={plan?.name}
          onDismiss={() => {
            setShowAuthPanel(false);
          }}
        />
      </Suspense>
    );
  }

  return null;
}
