import { describe, it, expect, beforeEach } from 'vitest';
import {
  reconcileSubscribedModelSelection,
} from './useCreateConversation';

describe('reconcileSubscribedModelSelection', () => {
  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
  });

  it('retains effort when the resolved replacement model supports it', () => {
    const next = reconcileSubscribedModelSelection(
      {
        default: 'gpt-5.4',
        llm_configured: true,
        credential_status: 'valid',
        models: [{
          id: 'gpt-5.4',
          provider: 'openai',
          recommended: true,
          description: '',
          context_window: 200_000,
          effort_capabilities: { support: 'supported', levels: ['low'], native_default: { known: 'low' } },
        }],
      },
      'retired-model',
      'low',
    );

    expect(next).toEqual({ selectedModel: 'gpt-5.4', selectedEffort: 'low' });
  });

  it('validates a remembered effort against the selected access plan', () => {
    const plan = (name: string, levels: ('low' | 'none')[]) => ({
      plan: name,
      context_window: 200_000,
      effort_capabilities: { support: 'supported' as const, levels, native_default: { known: 'low' as const } },
      service_tier_capabilities: 'unsupported' as const,
    });
    const next = reconcileSubscribedModelSelection(
      {
        default: 'gpt-6-luna',
        llm_configured: true,
        credential_status: 'valid',
        models: [{
          id: 'gpt-6-luna',
          provider: 'openai',
          recommended: true,
          description: '',
          context_window: 200_000,
          effort_capabilities: { support: 'supported', levels: ['low'], native_default: { known: 'low' } },
          default_access_plan: 'codex',
          access_plans: [plan('codex', ['low']), plan('openai', ['none', 'low'])],
        }],
      },
      'gpt-6-luna',
      'none',
      'openai',
    );

    expect(next).toEqual({ selectedModel: 'gpt-6-luna', selectedEffort: 'none' });
  });

  it('clears effort when the resolved replacement model does not support it', () => {
    const next = reconcileSubscribedModelSelection(
      {
        default: 'gpt-5',
        llm_configured: true,
        credential_status: 'valid',
        models: [{
          id: 'gpt-5',
          provider: 'openai',
          recommended: true,
          description: '',
          context_window: 200_000,
          effort_capabilities: { support: 'unsupported' },
        }],
      },
      'retired-model',
      'low',
    );

    expect(next).toEqual({ selectedModel: 'gpt-5', selectedEffort: null });
  });

  it('uses the server default only when no valid remembered selection exists', () => {
    const data = {
      default: 'gpt-6.2-sol',
      llm_configured: true,
      credential_status: 'valid' as const,
      models: ['gpt-6.2-sol', 'gpt-6.2-astra'].map(id => ({
        id, provider: 'openai', recommended: true, description: '', context_window: 272_000,
        effort_capabilities: {
          support: 'supported' as const,
          levels: ['medium' as const, 'high' as const],
          native_default: { known: 'medium' as const },
        },
      })),
    };
    expect(reconcileSubscribedModelSelection(data, null, null))
      .toEqual({ selectedModel: 'gpt-6.2-sol', selectedEffort: null });
    expect(reconcileSubscribedModelSelection(data, 'gpt-6.2-astra', 'high'))
      .toEqual({ selectedModel: 'gpt-6.2-astra', selectedEffort: 'high' });
  });

});
