import { act, cleanup, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CreateProductConversationRequest, CreateProductConversationResponse, ModelsResponse } from '../api';
import { useCreateConversation } from './useCreateConversation';

const { apiMock, modelsData } = vi.hoisted(() => ({
  apiMock: {
    getEnv: vi.fn().mockResolvedValue({ home_dir: '/home/user' }),
    listRecentManagementRootSuggestions: vi.fn().mockResolvedValue({ suggestions: [] }),
    createProductConversation: vi.fn<(request: CreateProductConversationRequest) => Promise<CreateProductConversationResponse>>(),
    getProductConversationCreation: vi.fn(() => new Promise(() => {})),
  },
  modelsData: {
    models: [{
      id: 'gpt-6.2-sol', provider: 'OpenAI', description: '', context_window: 272_000, recommended: true,
      effort_capabilities: { support: 'supported', levels: ['low', 'high'] },
      service_tier_capabilities: 'supported',
      default_access_plan: 'codex',
      access_plans: [
        { plan: 'codex', context_window: 272_000, effort_capabilities: { support: 'supported', levels: ['low', 'high'] }, service_tier_capabilities: 'supported' },
        { plan: 'openai', context_window: 1_000_000, effort_capabilities: { support: 'supported', levels: ['low'] }, service_tier_capabilities: 'unsupported' },
      ],
    }],
    default: 'gpt-6.2-sol',
    llm_configured: true,
    credential_status: 'valid',
  } as ModelsResponse,
}));

vi.mock('../api', async () => ({
  ...await vi.importActual<typeof import('../api')>('../api'),
  api: apiMock,
}));
vi.mock('../modelsPoller', () => ({
  subscribeModels: (listener: (data: ModelsResponse) => void) => { listener(modelsData); return () => {}; },
}));
vi.mock('../productCreationStore', async () => ({
  ...await vi.importActual<typeof import('../productCreationStore')>('../productCreationStore'),
  activeProductCreationRequestId: () => null,
  activateProductCreationRequest: vi.fn(),
  readProductCreationRequest: vi.fn(async () => null),
  storeProductCreationRequest: vi.fn(async () => {}),
  clearProductCreationRequest: vi.fn(async () => {}),
}));

async function prepare() {
  const hook = renderHook(() => useCreateConversation(vi.fn()));
  await act(async () => {
    await apiMock.getEnv.mock.results.at(-1)?.value;
    hook.result.current.setDirStatus('exists');
    hook.result.current.setDraft('Do the thing');
  });
  return hook;
}

describe('useCreateConversation access plan', () => {
  beforeEach(() => {
    localStorage.clear();
    localStorage.setItem('phoenix-last-cwd', '/repo');
    apiMock.createProductConversation.mockReset().mockResolvedValue({ request_id: 'r', product_conversation_id: 'p' } as CreateProductConversationResponse);
  });
  afterEach(() => { cleanup(); });

  it('omits access_plan for the routing default plan', async () => {
    const hook = await prepare();
    act(() => { hook.result.current.setSelectedAccessPlan('codex'); });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    expect(apiMock.createProductConversation.mock.calls[0]![0]).not.toHaveProperty('access_plan');
  });

  it('includes an overriding plan', async () => {
    const hook = await prepare();
    act(() => { hook.result.current.setSelectedAccessPlan('openai'); });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation.mock.calls[0]![0]).toMatchObject({ model: 'gpt-6.2-sol', access_plan: 'openai' });
  });

  it('drops effort the selected plan does not support', async () => {
    const hook = await prepare();
    act(() => { hook.result.current.setSelectedEffort('high'); });
    expect(hook.result.current.selectedEffort).toBe('high');
    act(() => { hook.result.current.setSelectedAccessPlan('openai'); });
    expect(hook.result.current.selectedEffort).toBeNull();
  });
});
