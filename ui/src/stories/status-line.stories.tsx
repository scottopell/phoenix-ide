import type { Story } from '@ladle/react';
import { StatusLineFixture, type StatusLineScenarioId } from '../fixtures/statusLine';

const storyFor = (id: StatusLineScenarioId): Story => function StatusLineStory() {
  return <StatusLineFixture scenario={id} />;
};

export const Working = storyFor('working');
Working.storyName = 'working';

export const WorkingRetry = storyFor('working-retry');
WorkingRetry.storyName = 'working-retry';

export const SubAgents = storyFor('sub-agents');
SubAgents.storyName = 'sub-agents';

export const Reconnecting = storyFor('reconnecting');
Reconnecting.storyName = 'reconnecting';

export const IdleDetails = storyFor('idle-details');
IdleDetails.storyName = 'idle-details';

export const CoordinatorWorking = storyFor('coordinator-working');
CoordinatorWorking.storyName = 'coordinator-working';

export const CoordinatorDetails = storyFor('coordinator-details');
CoordinatorDetails.storyName = 'coordinator-details';

export const IdleDetailsTallComposer = storyFor('idle-details-tall-composer');
IdleDetailsTallComposer.storyName = 'idle-details-tall-composer';
