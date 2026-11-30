export const statusLineScenarios = [
  { id: 'working', title: 'Awaiting LLM response for 12s' },
  { id: 'working-retry', title: 'Working with a retry modifier' },
  { id: 'sub-agents', title: 'Sub-agent progress' },
  { id: 'reconnecting', title: 'Reconnecting with frozen last-known activity' },
  { id: 'idle-details', title: 'Ordinary details open' },
  { id: 'idle-details-tall-composer', title: 'Ordinary details above a tall composer' },
  { id: 'coordinator-working', title: 'Coordinator working, details closed' },
  { id: 'coordinator-details', title: 'Coordinator details opened by attention' },
] as const;

export type StatusLineScenarioId = (typeof statusLineScenarios)[number]['id'];
