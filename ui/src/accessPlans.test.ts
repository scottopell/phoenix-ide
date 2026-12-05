import { describe, expect, it } from 'vitest';
import type { ModelInfo } from './api';
import { createAccessPlanOverride, upgradeAccessPlan } from './accessPlans';

const route = (plan: string) => ({
  plan,
  context_window: 200_000,
  effort_capabilities: { support: 'unknown' as const },
  service_tier_capabilities: 'unsupported' as const,
});

const multi = {
  id: 'gpt-6.2-sol',
  provider: 'OpenAI',
  description: '',
  context_window: 200_000,
  recommended: true,
  default_access_plan: 'codex',
  access_plans: [route('codex'), route('openai')],
} as unknown as ModelInfo;

describe('upgradeAccessPlan', () => {
  it('sends the plan explicitly for every switch on a multi-plan model', () => {
    expect(upgradeAccessPlan(multi, 'openai', 'codex', true)).toBe('openai');
    expect(upgradeAccessPlan(multi, 'codex', 'openai', true)).toBe('codex');
    expect(upgradeAccessPlan(multi, 'codex', 'codex', false)).toBe('codex');
  });

  it('keeps the current plan on a same-model update without naming it', () => {
    expect(upgradeAccessPlan(multi, 'codex', 'codex', true)).toBeUndefined();
    expect(upgradeAccessPlan(multi, 'company', 'company', true)).toBeUndefined();
  });

  it('omits the default plan when the current plan is unknown', () => {
    expect(upgradeAccessPlan(multi, 'codex', null, true)).toBeUndefined();
    expect(upgradeAccessPlan(multi, 'openai', null, true)).toBe('openai');
  });
});

describe('createAccessPlanOverride', () => {
  it('sends only a non-default advertised plan', () => {
    expect(createAccessPlanOverride(multi, 'codex')).toBeUndefined();
    expect(createAccessPlanOverride(multi, 'openai')).toBe('openai');
    expect(createAccessPlanOverride(multi, 'unknown')).toBeUndefined();
  });
});
