import type { AccessPlanInfo, ModelInfo, ModelsResponse } from './api';

/** Plan names serving `model`, in routing order. Empty on servers without access plans. */
export function modelPlanNames(model: ModelInfo | null | undefined): string[] {
  return model?.access_plans?.map((route) => route.plan) ?? [];
}

export function defaultAccessPlan(model: ModelInfo | null | undefined): string | null {
  return model?.default_access_plan ?? model?.access_plans?.[0]?.plan ?? null;
}

export function hasPlanChoice(model: ModelInfo | null | undefined): boolean {
  return (model?.access_plans?.length ?? 0) > 1;
}

/**
 * The model as served by `plan`: context window, effort and Fast capabilities
 * come from the matching route. Unknown/absent plans return the model as-is
 * (its top-level fields are the default route's values).
 */
export function resolvePlanRoute(model: ModelInfo, plan: string | null | undefined): ModelInfo {
  if (!plan) return model;
  const route = model.access_plans?.find((candidate) => candidate.plan === plan);
  if (!route) return model;
  return {
    ...model,
    context_window: route.context_window,
    continuation_threshold: route.continuation_threshold,
    effort_capabilities: route.effort_capabilities,
    service_tier_capabilities: route.service_tier_capabilities,
  };
}

/** Plan to send on create: only when it overrides the model's routing default. */
export function createAccessPlanOverride(model: ModelInfo | null | undefined, plan: string | null | undefined): string | undefined {
  if (!model || !plan) return undefined;
  if (!modelPlanNames(model).includes(plan)) return undefined;
  return plan === defaultAccessPlan(model) ? undefined : plan;
}

/**
 * Plan to send on upgrade. Omission means "keep current plan for the same
 * model / routing default for a new model". A same-model update that keeps
 * the current plan omits it, so a pinned plan a listing no longer advertises
 * is never replaced implicitly. Otherwise the plan is sent whenever it differs
 * from the current plan or the model has more than one plan. When the current
 * plan is unknown (not yet pinned or loaded), only a plan the user picked away
 * from the model's default is sent.
 */
export function upgradeAccessPlan(
  model: ModelInfo | null | undefined,
  plan: string | null | undefined,
  currentPlan: string | null | undefined,
  sameModel: boolean,
): string | undefined {
  if (!model || !plan) return undefined;
  if (currentPlan == null) return plan === defaultAccessPlan(model) ? undefined : plan;
  if (sameModel && plan === currentPlan) return undefined;
  if (plan !== currentPlan || hasPlanChoice(model)) return plan;
  return undefined;
}

export function findModel(models: ModelsResponse | null | undefined, id: string | null | undefined): ModelInfo | null {
  if (!models || !id) return null;
  return models.models.find((model) => model.id === id) ?? null;
}

/**
 * Helper plan a credential panel should run. With one helper plan the server
 * picks it, so nothing is named. With several, prefer `preferred` (e.g. the
 * conversation's pinned plan) when it needs sign-in, then the first plan
 * needing sign-in, then `preferred`, then the first helper plan.
 */
export function helperPlanToRun(
  accessPlans: readonly AccessPlanInfo[] | null | undefined,
  preferred?: string | null,
): string | undefined {
  const helpers = (accessPlans ?? []).filter((plan) => plan.auth_kind === 'helper');
  if (helpers.length <= 1) return undefined;
  const needsSignIn = (plan: AccessPlanInfo) =>
    plan.credential_status !== 'valid' && plan.credential_status !== 'not_configured';
  const pinned = helpers.find((plan) => plan.name === preferred);
  if (pinned && needsSignIn(pinned)) return pinned.name;
  return (helpers.find(needsSignIn) ?? pinned ?? helpers[0])?.name;
}
