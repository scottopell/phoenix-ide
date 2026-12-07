import { useEffect, useMemo, useState } from 'react';
import { MemoryRouter } from 'react-router-dom';
import { api, type ConversationState, type ModelInfo } from '../../api';
import { StateBar } from '../../components/StateBar';
import type { ConversationPrStatusHandle } from '../../hooks/useConversationPrStatus';
import {
  mobileMultiPrActiveSelection,
  mobileMultiPrActiveStatus,
  mobileMultiPrAssociatedPrs,
  mobileMultiPrConversation,
} from '../mobileMultiPrConversation/scenarios';
import type { StatusLineScenarioId } from './scenarios';
import '../../index.css';
import '../../pages/CoordinatorPage.css';
import './renderFixture.css';

const MODELS: ModelInfo[] = [{
  id: 'gpt-6.2-sol', provider: 'OpenAI', description: 'Fixture model', context_window: 272_000, recommended: true,
  effort_capabilities: { support: 'supported', levels: ['low', 'medium', 'high'], native_default: { known: 'medium' } },
  service_tier_capabilities: 'supported',
}];

const PR_HANDLE: ConversationPrStatusHandle = {
  state: { status: 'ready', prStatus: mobileMultiPrActiveStatus },
  refresh: async () => mobileMultiPrActiveStatus,
  refreshForSafety: async () => mobileMultiPrActiveStatus,
  refreshAfterMutation: async () => mobileMultiPrActiveStatus,
  activeSelection: mobileMultiPrActiveSelection,
  activePrSummary: mobileMultiPrAssociatedPrs[1]!,
  ambiguous: false,
  pinActivePr: async () => undefined,
  resumeInference: async () => undefined,
};

function convStateFor(id: StatusLineScenarioId): ConversationState {
  if (id.startsWith('idle-details') || id === 'coordinator-details') return { type: 'idle' };
  if (id === 'sub-agents') return {
    type: 'awaiting_sub_agents',
    pending: [{ agent_id: 'a2', task: 'Check mobile' }],
    completed_results: [
      { agent_id: 'a0', task: 'Check desktop', outcome: { type: 'success', result: 'ok' } },
      { agent_id: 'a1', task: 'Check tablet', outcome: { type: 'success', result: 'ok' } },
    ],
  };
  return { type: 'llm_requesting', attempt: 1 };
}

/** The status line in the pane width the app gives it: full width on compact layouts, beside a
 *  fixed-width sidebar on desktop. */
export function StatusLineFixture({ scenario }: { scenario: StatusLineScenarioId }) {
  const [ready, setReady] = useState(false);
  const [connectionState, setConnectionState] = useState<'connected' | 'reconnecting'>('connected');
  // A fixed 12s offset sampled at mount; captures settle before the next tick matters.
  const startedAt = useMemo(() => Date.now() - 12_000, []);
  const lastEvent = useMemo(() => ({ current: Date.now() }), []);
  const isCoordinator = scenario.startsWith('coordinator');

  useEffect(() => {
    const theme = new URLSearchParams(window.location.search).get('theme') === 'light' ? 'light' : 'dark';
    document.documentElement.dataset['theme'] = theme;
    const list = api.listReminders;
    api.listReminders = async () => ({ awaiting_admission: 0, reminders: [{
      id: 'wake', product_conversation_id: 'fixture', text: 'Check the deploy',
      due_at_us: (Date.now() + 3_600_000) * 1000, timezone: 'UTC', revision: 1, created_at_us: 1,
      state: { kind: 'scheduled' },
    }] });
    setReady(true);
    return () => { api.listReminders = list; };
  }, []);

  useEffect(() => {
    if (!ready) return;
    if (scenario === 'reconnecting') setConnectionState('reconnecting');
    if (scenario.startsWith('idle-details')) document.querySelector<HTMLButtonElement>('.statebar-conversation-extension-toggle, .statebar-chevron')?.click();
    const settle = () => {
      if (!document.querySelector('.statebar-reminder, .statebar-mobile-section--reminders')) return;
      // The frozen snapshot reaches the DOM on the render after the connection drops.
      if (scenario === 'reconnecting' && !document.querySelector('.state-text[title*="last:"]')) return;
      observer.disconnect();
      document.documentElement.dataset['statusLineFixtureReady'] = scenario;
    };
    const observer = new MutationObserver(settle);
    observer.observe(document.body, { childList: true, subtree: true });
    settle();
    return () => {
      observer.disconnect();
      delete document.documentElement.dataset['statusLineFixtureReady'];
    };
  }, [ready, scenario]);

  if (!ready) return null;
  return (
    <MemoryRouter>
      <div className="status-line-fixture">
        <aside className="status-line-fixture__sidebar" aria-hidden="true" />
        <main id="app" className="status-line-fixture__pane">
          <section className="status-line-fixture__transcript">Conversation transcript</section>
          <section id="input-area" className="status-line-fixture__input" style={scenario === 'idle-details-tall-composer' ? { minHeight: 240 } : undefined}>Message Phoenix…</section>
          <StateBar
            conversation={isCoordinator
              ? { ...mobileMultiPrConversation, conv_mode_label: 'Coordinator', branch_name: null, base_branch: null, task_title: null, slug: 'ember', cwd: '/coordinator' }
              : mobileMultiPrConversation}
            displayName={isCoordinator ? 'Ember' : 'Improve conversations with multiple pull requests'}
            convState={convStateFor(scenario)}
            connectionState={connectionState}
            connectionAttempt={connectionState === 'reconnecting' ? 2 : 0}
            nextRetryIn={null}
            contextWindowUsed={scenario === 'working-retry' ? 232_000 : 64_000}
            modelContextWindow={272_000}
            availableModels={MODELS}
            onUpgradeModel={() => undefined}
            phaseStateUpdatedAt={startedAt}
            lastSseEventAtRef={lastEvent}
            turnRetryContext={scenario === 'working-retry' ? { attempt: 2, maxAttempts: 5, reasonText: 'rate limit' } : null}
            reminders={{ conversationId: 'fixture', readOnly: false }}
            {...(isCoordinator ? {} : { prStatusHandle: PR_HANDLE, workActionsAvailable: false })}
            onOpenFiles={window.matchMedia('(max-width: 1024px)').matches ? () => undefined : undefined}
            conversationExtension={isCoordinator ? {
              attention: scenario === 'coordinator-details' ? 'admission-failed:fixture' : null,
              summary: (
                <span className="global-statebar-summary">
                  <span>Watching 3</span><span>Running 1</span>
                  <span className="global-statebar-summary__auto">Auto On · Failed</span>
                </span>
              ),
              details: (
                <div className="global-statebar-activity__details">
                  <section className="global-active-watches" aria-label="Active watches">
                    <strong>Watching</strong>
                    <div className="global-active-watch"><div><a href="#w">Review release readiness</a><span>Working</span></div></div>
                  </section>
                  <section className="global-live-commands" aria-label="Running commands">
                    <strong>Running</strong>
                    <div className="global-live-command"><div><code>pnpm test</code></div></div>
                  </section>
                </div>
              ),
            } : undefined}
          />
        </main>
      </div>
    </MemoryRouter>
  );
}
