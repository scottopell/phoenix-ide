import type { WorkActionsScenario, WorkActionsScenarioId } from './types';
import { workActionsScenarioDefinitions } from './types';

const scenarios: Record<WorkActionsScenarioId, Omit<WorkActionsScenario, 'id' | 'title'>> = {
  'idle-work': {
    description: 'Close an idle conversation.',
    convModeLabel: 'Work',
    phaseType: 'idle',
    continuedInConvId: null,
  },
  'continued-work': {
    description: 'Work has continued in another conversation; close actions are suppressed.',
    convModeLabel: 'Work',
    phaseType: 'idle',
    continuedInConvId: 'continued-conversation',
  },
  'stuck-work': {
    description: 'A stuck conversation exposes lifecycle Close actions.',
    convModeLabel: 'Work',
    phaseType: 'error',
    continuedInConvId: null,
  },
};

export const workActionsScenarios: WorkActionsScenario[] = workActionsScenarioDefinitions.map(({ id, title }) => ({
  id,
  title,
  ...scenarios[id],
}));

export function getWorkActionsScenario(id: string | null | undefined): WorkActionsScenario {
  return workActionsScenarios.find((scenario) => scenario.id === id) ?? workActionsScenarios[0]!;
}
