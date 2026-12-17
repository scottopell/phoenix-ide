import { useEffect } from 'react';
import { MemoryRouter } from 'react-router-dom';
import { StateBar } from '../../components/StateBar';
import { WorkControlBar } from '../../components/WorkActions';
import { ViewerSlotProvider } from '../../contexts/ViewerSlotContext';
import type { ModelInfo } from '../../api';
import '../../index.css';
import './renderFixture.css';
import { mobileMultiPrConversation } from './scenarios';
import type { MobileMultiPrConversationScenario } from './types';

interface Props {
  scenario: MobileMultiPrConversationScenario;
}

function markReadyWhenRendered(scenario: MobileMultiPrConversationScenario): () => void {
  let cancelled = false;
  let observer: MutationObserver | null = null;

  const settle = () => {
    if (cancelled) return;
    const stateBar = document.querySelector<HTMLElement>('#state-bar.statebar-mobile');
    if (!stateBar) return;

    if (scenario.expanded && stateBar.getAttribute('aria-expanded') !== 'true') {
      stateBar.querySelector<HTMLButtonElement>('.statebar-chevron')?.click();
      return;
    }

    if (scenario.stateBarDialog === 'model' && !document.querySelector('.model-selection-dialog[open]')) {
      const trigger = document.querySelector<HTMLButtonElement>('.conv-model--button');
      if (!trigger) return;
      trigger.click();
      return;
    }
    if (scenario.stateBarDialog === 'model') {
      const fastOption = document.querySelector<HTMLButtonElement>('.model-selection-dialog [aria-label="Select speed"] [role="radio"]:last-child');
      if (!fastOption) return;
      if (fastOption.getAttribute('aria-checked') !== 'true') {
        fastOption.click();
        return;
      }
    }

    if (scenario.stateBarDialog === 'model' && !document.querySelector('.selection-dialog[open]')) return;
    if (scenario.id === 'model-locked' && !document.querySelector('.conv-model-lock-reason')) return;
    document.documentElement.dataset['mobileMultiPrConversationFixtureReady'] = scenario.id;
    observer?.disconnect();
  };

  observer = new MutationObserver(settle);
  observer.observe(document.body, { attributes: true, childList: true, subtree: true });
  settle();

  return () => {
    cancelled = true;
    observer?.disconnect();
  };
}

const fixtureModels: ModelInfo[] = [
  {
    id: 'gpt-6.2-sol',
    provider: 'OpenAI',
    description: 'GPT-6.2 Sol (frontier)',
    context_window: 272_000,
    recommended: true,
    effort_capabilities: { support: 'supported', levels: ['none', 'low', 'medium', 'high', 'xhigh'], native_default: { known: 'medium' } },
    service_tier_capabilities: 'supported',
  },
  {
    id: 'claude-opus-5-5',
    provider: 'anthropic',
    description: 'Most capable model for complex implementation work',
    context_window: 200_000,
    recommended: true,
    effort_capabilities: { support: 'supported', levels: ['medium', 'high', 'max'], native_default: { known: 'high' } },
    service_tier_capabilities: 'unsupported',
  },
];

export function MobileMultiPrConversationFixture({ scenario }: Props) {
  useEffect(() => {
    const previousTheme = document.documentElement.dataset['theme'];
    delete document.documentElement.dataset['mobileMultiPrConversationFixtureReady'];
    document.documentElement.dataset['theme'] = 'dark';
    const stopSettling = markReadyWhenRendered(scenario);
    return () => {
      stopSettling();
      delete document.documentElement.dataset['mobileMultiPrConversationFixtureReady'];
      if (previousTheme === undefined) delete document.documentElement.dataset['theme'];
      else document.documentElement.dataset['theme'] = previousTheme;
    };
  }, [scenario]);

  return (
    <MemoryRouter initialEntries={[`/c/${mobileMultiPrConversation.slug}`]}>
      <main
        id="app"
        className="mobile-multi-pr-conversation-fixture"
        data-mobile-multi-pr-conversation-fixture={scenario.id}
      >
        <section className="mobile-multi-pr-conversation-fixture-transcript" aria-label="Conversation transcript">
          <div className="mobile-multi-pr-conversation-fixture-message">
            <strong>Assistant</strong>
            <p>Workspace review is complete. I’m ready for the next step.</p>
          </div>
        </section>
        <ViewerSlotProvider browserSessionActive={false}>
          <WorkControlBar
            conversationId={mobileMultiPrConversation.id}
            convModeLabel="Work"
            phaseType={scenario.inFlight ? 'llm_requesting' : 'idle'}
            continuedInConvId={null}
          />
          <section className="mobile-multi-pr-conversation-fixture-input" aria-label="Message input preview">
            <span>Message Phoenix…</span>
            <button type="button">Send</button>
          </section>
          <StateBar
            conversation={mobileMultiPrConversation}
            convState={scenario.inFlight ? { type: 'llm_requesting', attempt: 1 } : { type: 'idle' }}
            connectionState="connected"
            connectionAttempt={0}
            nextRetryIn={null}
            contextWindowUsed={48_000}
            modelContextWindow={272_000}
            availableModels={fixtureModels}
            onUpgradeModel={async () => undefined}
            onOpenFiles={() => undefined}
          />
        </ViewerSlotProvider>
      </main>
    </MemoryRouter>
  );
}
