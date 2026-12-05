import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { SettingsFields } from './SettingsFields';
import type { ModelsResponse } from '../api';

vi.mock('./DirectoryPicker', () => ({ DirectoryPicker: () => null }));

const models: ModelsResponse = {
  models: [
    {
      id: 'multi', provider: 'OpenAI', description: '', context_window: 272_000, recommended: true,
      effort_capabilities: { support: 'supported', levels: ['low', 'high'] },
      default_access_plan: 'codex',
      access_plans: [
        { plan: 'codex', context_window: 272_000, effort_capabilities: { support: 'supported', levels: ['low', 'high'] }, service_tier_capabilities: 'supported' },
        { plan: 'openai', context_window: 1_000_000, effort_capabilities: { support: 'supported', levels: ['low'] }, service_tier_capabilities: 'unsupported' },
      ],
    },
    {
      id: 'single', provider: 'Anthropic', description: '', context_window: 200_000, recommended: true,
      effort_capabilities: { support: 'supported', levels: ['low', 'high'] },
      default_access_plan: 'anthropic',
      access_plans: [
        { plan: 'anthropic', context_window: 200_000, effort_capabilities: { support: 'supported', levels: ['low', 'high'] }, service_tier_capabilities: 'unsupported' },
      ],
    },
  ],
  default: 'multi',
  llm_configured: true,
  credential_status: 'valid',
};

function renderFields(selectedModel: string, selectedAccessPlan: string | null = null, setSelectedAccessPlan = vi.fn()) {
  render(
    <SettingsFields
      cwd="/repo" setCwd={vi.fn()} onDirStatusChange={vi.fn()}
      selectedModel={selectedModel} setSelectedModel={vi.fn()}
      selectedEffort={null} setSelectedEffort={vi.fn()}
      models={models} showAllModels={false} setShowAllModels={vi.fn()}
      selectedAccessPlan={selectedAccessPlan} setSelectedAccessPlan={setSelectedAccessPlan}
    />,
  );
  return setSelectedAccessPlan;
}

describe('SettingsFields access plan', () => {
  it('hides the via select for single-plan models', () => {
    renderFields('single');
    expect(screen.queryByRole('combobox', { name: 'Access plan' })).not.toBeInTheDocument();
  });

  it('shows the via select for multi-plan models, defaulting to the routing default', () => {
    const setPlan = renderFields('multi');
    const select = screen.getByRole('combobox', { name: 'Access plan' });
    expect(select).toHaveValue('codex');
    fireEvent.change(select, { target: { value: 'openai' } });
    expect(setPlan).toHaveBeenCalledWith('openai');
  });

  it('follows the selected plan effort capabilities', () => {
    renderFields('multi', 'openai');
    expect(screen.queryByRole('option', { name: 'High' })).not.toBeInTheDocument();
    expect(screen.getByRole('option', { name: 'Low' })).toBeInTheDocument();
  });
});
