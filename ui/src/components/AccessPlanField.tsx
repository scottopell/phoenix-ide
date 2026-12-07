import { useId } from 'react';
import type { AccessPlanInfo, ModelInfo } from '../api';
import { defaultAccessPlan } from '../accessPlans';
import './AccessPlanField.css';

const AUTH_LABEL: Record<AccessPlanInfo['auth_kind'], string> = {
  codex_oauth: 'ChatGPT subscription',
  env: 'Configured API credential',
  helper: 'Credential helper',
  mock: 'Mock provider',
};
const contextNumber = new Intl.NumberFormat(undefined, { notation: 'compact' });

function credentialLabel(plan: AccessPlanInfo): string | null {
  if (plan.unavailable_reason) return plan.unavailable_reason;
  switch (plan.credential_status) {
    case 'required': return 'Sign-in required';
    case 'running': return 'Signing in…';
    case 'failed': return 'Sign-in failed';
    case 'not_configured': return 'Credential unavailable';
    case 'valid': return null;
  }
}

export function AccessPlanField({ model, choices, plans, value, current, disabled, onChange }: {
  model: ModelInfo | null | undefined;
  choices: readonly string[];
  plans: readonly AccessPlanInfo[] | undefined;
  value: string | null;
  current?: string | null;
  disabled?: boolean;
  onChange: (plan: string) => void;
}) {
  const id = useId();
  if (!value || choices.length === 0) return null;
  const defaultPlan = defaultAccessPlan(model);
  const route = model?.access_plans?.find((route) => route.plan === value);
  const plan = plans?.find((plan) => plan.name === value);
  const optionLabel = (name: string) => {
    if (name === current && !model?.access_plans?.some((route) => route.plan === name)) {
      return `${name} (current, unlisted)`;
    }
    return name === defaultPlan ? `${name} (default)` : name;
  };
  const status = plan ? credentialLabel(plan) : null;
  const details = [
    plan && AUTH_LABEL[plan.auth_kind],
    route && `${contextNumber.format(route.context_window)} context`,
    route?.service_tier_capabilities === 'supported' && 'Fast available',
  ].filter(Boolean);

  return (
    <div className="access-plan-field">
      {choices.length > 1 ? (
        <>
          <label className="access-plan-field__label" htmlFor={id}>Access plan</label>
          <select
            id={id}
            className="settings-select"
            aria-describedby={`${id}-details`}
            value={value}
            disabled={disabled}
            onChange={(event) => onChange(event.target.value)}
          >
            {choices.map((name) => <option key={name} value={name}>{optionLabel(name)}</option>)}
          </select>
        </>
      ) : (
        <>
          <span className="access-plan-field__label">Access plan</span>
          <span className="access-plan-field__value">{optionLabel(value)}</span>
        </>
      )}
      <div id={`${id}-details`} className="access-plan-field__details">
        {details.join(' · ')}
        {status && <span className="access-plan-field__status">{status}</span>}
      </div>
    </div>
  );
}
