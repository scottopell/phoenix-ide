import { describe, expect, it } from 'vitest';
import type { AccessPlanInfo, ModelInfo } from './api';
import { createAccessPlanOverride, helperPlanToRun, resolvePlanRoute, upgradeAccessPlan } from './accessPlans';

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

describe('helperPlanToRun', () => {
  const helper = (name: string, credential_status: AccessPlanInfo['credential_status']): AccessPlanInfo => ({
    name,
    auth_kind: 'helper',
    unavailable_reason: null,
    listing_status: 'not_configured',
    credential_status,
  });

  it('names nothing when one helper plan exists', () => {
    expect(helperPlanToRun([helper('gw', 'required')], 'gw')).toBeUndefined();
  });

  it('prefers a pinned plan that needs sign-in, then any plan that does', () => {
    const plans = [helper('a', 'valid'), helper('b', 'required')];
    expect(helperPlanToRun(plans, 'a')).toBe('b');
    expect(helperPlanToRun(plans, 'codex')).toBe('b');
    expect(helperPlanToRun(plans)).toBe('b');
    expect(helperPlanToRun([helper('a', 'failed'), helper('b', 'required')], 'b')).toBe('b');
    expect(helperPlanToRun([helper('a', 'valid'), helper('b', 'valid')], 'b')).toBe('b');
  });
});

describe('resolvePlanRoute', () => {
  it('uses the pinned plan context window and compaction threshold together', () => {
    const model = {
      ...multi,
      context_window: 272_000,
      continuation_threshold: 244_800,
      access_plans: [
        { ...route('codex'), context_window: 272_000, continuation_threshold: 244_800 },
        { ...route('openai'), context_window: 1_050_000, continuation_threshold: 400_000 },
      ],
    } as ModelInfo;
    expect(resolvePlanRoute(model, 'openai')).toMatchObject({
      context_window: 1_050_000,
      continuation_threshold: 400_000,
    });
  });
});
