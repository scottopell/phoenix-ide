export const workActionsScenarioDefinitions = [
  { id: 'idle-work', title: 'Workspace ready' },
  { id: 'continued-work', title: 'Continued elsewhere' },
  { id: 'stuck-work', title: 'Work needs attention' },
] as const;

export type WorkActionsScenarioId = (typeof workActionsScenarioDefinitions)[number]['id'];

export interface WorkActionsScenario {
  id: WorkActionsScenarioId;
  title: string;
  description: string;
  convModeLabel: string;
  phaseType: string;
  continuedInConvId: string | null;
}
