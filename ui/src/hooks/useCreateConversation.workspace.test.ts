import { act, cleanup, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CreateProductConversationRequest, CreateProductConversationResponse, ModelsResponse } from '../api';
import { ApiResponseError } from '../api';
import { useCreateConversation } from './useCreateConversation';

const { apiMock, modelsData } = vi.hoisted(() => ({
  apiMock: {
    getEnv: vi.fn().mockResolvedValue({ home_dir: '/home/user' }),
    creationRecoveryDestination: vi.fn().mockResolvedValue('ordinary'),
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

describe('useCreateConversation workspace choice', () => {
  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    localStorage.setItem('phoenix-last-cwd', '/repo');
    apiMock.createProductConversation.mockReset().mockResolvedValue({ request_id: 'r', product_conversation_id: 'p' } as CreateProductConversationResponse);
  });
  afterEach(() => { cleanup(); });

  it('blocks a known-stale managed selection without falling back to cwd or losing the draft', async () => {
    const hook = await prepare();
    const project = { id: 'p', name: 'P', checkout_one: '/first', checkout_two: null, shared_folder: null };
    act(() => { hook.result.current.selectManagedProject(project); hook.result.current.invalidateManagedProject(); });
    expect(hook.result.current.canSend).toBe(false);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    expect(hook.result.current.draft).toBe('Do the thing');
    act(() => { hook.result.current.selectManagedProject({ ...project, checkout_one: '/new' }); });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
  });

  it('does not carry shared checkout consent to another Project, changed roots, or ordinary creation', async () => {
    const hook = await prepare();
    const project = { id: 'p', name: 'P', checkout_one: '/first', checkout_two: '/second', shared_folder: '/shared' };
    act(() => hook.result.current.selectManagedProject(project));
    act(() => hook.result.current.setWorkspace('use_this_checkout'));
    act(() => hook.result.current.selectManagedProject({ ...project, checkout_two: '/changed' }));
    expect(hook.result.current.workspace).toBe('managed_worktree');
    act(() => hook.result.current.setWorkspace('use_this_checkout'));
    act(() => hook.result.current.selectManagedProject({ ...project, id: 'other' }));
    expect(hook.result.current.workspace).toBe('managed_worktree');
    act(() => hook.result.current.setWorkspace('use_this_checkout'));
    act(() => { hook.result.current.selectManagedProject(null); hook.result.current.setIsGitDir(true); });
    expect(hook.result.current.workspace).toBe('managed_worktree');
  });

  it('omits workspace by default, even for a Git directory', async () => {
    const hook = await prepare();
    act(() => { hook.result.current.setIsGitDir(true); });
    expect(hook.result.current.workspace).toBe('managed_worktree');
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation.mock.calls[0]![0]).not.toHaveProperty('workspace');
  });

  it('sends use_this_checkout only when chosen for a Git directory', async () => {
    const hook = await prepare();
    act(() => { hook.result.current.setIsGitDir(true); hook.result.current.setWorkspace('use_this_checkout'); });
    expect(hook.result.current.workspace).toBe('use_this_checkout');
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation.mock.calls[0]![0]).toMatchObject({ cwd: '/repo', workspace: 'use_this_checkout' });
  });

  it('falls back to managed when the directory is not known to be Git', async () => {
    const hook = await prepare();
    act(() => { hook.result.current.setIsGitDir(true); hook.result.current.setWorkspace('use_this_checkout'); });
    act(() => { hook.result.current.setIsGitDir(false); });
    expect(hook.result.current.workspace).toBe('managed_worktree');
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation.mock.calls[0]![0]).not.toHaveProperty('workspace');
  });

  it('a changed choice is a different request, an unchanged one replays the same id', async () => {
    apiMock.createProductConversation.mockRejectedValue(new ApiResponseError('Rejected', 400));
    const hook = await prepare();
    act(() => { hook.result.current.setIsGitDir(true); });
    await act(async () => { await hook.result.current.handleSend(); });
    await act(async () => { await hook.result.current.handleSend(); });
    const [first, second] = apiMock.createProductConversation.mock.calls.map(([request]) => request.request_id);
    expect(second).toBe(first);
    act(() => { hook.result.current.setWorkspace('use_this_checkout'); });
    await act(async () => { await hook.result.current.handleSend(); });
    const third = apiMock.createProductConversation.mock.calls[2]![0];
    expect(third.request_id).not.toBe(first);
    expect(third.workspace).toBe('use_this_checkout');
  });

  it('Start over requires fresh consent even when the recorded choice was shared', async () => {
    const hook = await prepare();
    act(() => { hook.result.current.setIsGitDir(true); });
    const row = { cwd: '/repo', objective: 'again', model: 'gpt-6.2-sol', effort: null, images: [], llm_language: null };
    await act(async () => { hook.result.current.startOverFromCreation('old', { ...row, workspace: 'use_this_checkout' }); });
    await vi.waitFor(() => expect(hook.result.current.workspace).toBe('managed_worktree'));
    await act(async () => { hook.result.current.startOverFromCreation('old2', row); });
    await vi.waitFor(() => expect(hook.result.current.workspace).toBe('managed_worktree'));
  });
});
