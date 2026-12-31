import type { ChainView, ProductConversationHistorySnapshotView as ProductConversationSnapshotView, CoordinatorConversationSnapshotView } from '../../api';

export const productConversationScenarioDefinitions = [

  {
    id: 'desktop-multi-segment-qa-work',
    title: 'Desktop open product conversation / continuous transcript + ordinary composer',
    viewport: 'desktop',
    state: 'ready',
  },
  {
    id: 'mobile-open',
    title: 'Mobile open product conversation / continuous transcript + ordinary composer',
    viewport: 'mobile',
    state: 'ready',
  },
  {
    id: 'mobile-context-exhausted',
    title: 'Mobile context exhausted / reachable continuation handoff',
    viewport: 'mobile',
    state: 'ready',
  },
  {
    id: 'awaiting-continuation',
    title: 'Compaction in progress / latest-row status',
    viewport: 'mobile',
    state: 'ready',
  },
  {
    id: 'history-read-only',
    title: 'History product conversation / read-only handoff history',
    viewport: 'desktop',
    state: 'ready',
  },
  {
    id: 'loading',
    title: 'Loading skeleton',
    viewport: 'desktop',
    state: 'loading',
  },
  {
    id: 'error',
    title: 'Initial snapshot load error',
    viewport: 'desktop',
    state: 'error',
  },
  {
    id: 'latest-row-aligned-prefix-tail',
    title: 'Latest-row aligned prefix / completed steering / terminal tail',
    viewport: 'mobile',
    state: 'ready',
  },
  {
    id: 'long-history-110-messages',
    title: 'Long transcript / 110+ messages across multiple segments',
    viewport: 'desktop',
    state: 'ready',
  },
  {
    id: 'inline-message-reactions',
    title: 'Read and react / selected passages append to an existing draft',
    viewport: 'desktop',
    state: 'ready',
  },
  {
    id: 'input-provenance-continuation',
    title: 'API and internal input across a continued transcript with queued steering',
    viewport: 'desktop',
    state: 'ready',
  },
  { id: 'ordinary-lazy-history', title: 'Ordinary three-member lazy history', viewport: 'desktop', state: 'ready' },
  { id: 'global-lazy-history', title: 'Global three-member lazy history', viewport: 'desktop', state: 'ready' },
  { id: 'compact-events-ordinary', title: 'Compact ordinary events', viewport: 'desktop', state: 'ready' },
  { id: 'compact-events-global', title: 'Compact Global events', viewport: 'desktop', state: 'ready' },
  { id: 'compact-events-redacted', title: 'Redacted event evidence', viewport: 'desktop', state: 'ready' },
  { id: 'ember-tracking-observations', title: 'Saved Ember tracking observations across continued history', viewport: 'desktop', state: 'ready' },
  { id: 'ember-tracking-fallback', title: 'Untrusted and malformed Ember tracking lookalikes', viewport: 'desktop', state: 'ready' },
  { id: 'sub-agent-opening', title: 'Sub-agent child opening task stays navigable', viewport: 'desktop', state: 'ready' },
  { id: 'rail-navigation', title: 'Desktop rail over 64 chapters', viewport: 'desktop', state: 'ready' },
  { id: 'rail-navigation-narrow-pane', title: 'Desktop viewport with a pane too narrow for the rail', viewport: 'desktop', state: 'ready' },
  { id: 'rail-grouping', title: 'Tool-heavy turns grouped in the rail', viewport: 'desktop', state: 'ready' },
  { id: 'ask-navigation-queued', title: 'A pending agent question followed by queued prompts', viewport: 'desktop', state: 'ready' },
  { id: 'ask-navigation', title: 'Agent questions as navigation stops', viewport: 'desktop', state: 'ready' },
  { id: 'composer-focus', title: 'Composer focus ownership', viewport: 'desktop', state: 'ready' },
  { id: 'reminders-compact-due', title: 'Compact due reminder disclosure', viewport: 'mobile', state: 'ready' },
  { id: 'reminders-compact-scheduled', title: 'Compact scheduled reminder disclosure', viewport: 'mobile', state: 'ready' },
  { id: 'reminders-compact-cancelled', title: 'Compact cancelled reminder disclosure', viewport: 'mobile', state: 'ready' },
  { id: 'reminders-compact-empty', title: 'Compact empty reminder state', viewport: 'mobile', state: 'ready' },
  { id: 'reminders-initial-failure', title: 'Reminders initial GET failure', viewport: 'mobile', state: 'ready' },
  { id: 'reminders-alias-fallback-initial-failure', title: 'Conversation alias 404 fallback reminders initial GET failure', viewport: 'mobile', state: 'ready' },
  { id: 'reminders-loaded-stale-upcoming', title: 'Loaded stale and upcoming reminders', viewport: 'mobile', state: 'ready' },
  { id: 'reminders-retry-mutation-rejection', title: 'Reminder refresh retry and mutation conflict', viewport: 'mobile', state: 'ready' },
  { id: 'source-call-global', title: 'One-click Global source send', viewport: 'desktop', state: 'ready' },
  { id: 'source-call-ordinary', title: 'One-click historical ordinary source send', viewport: 'desktop', state: 'ready' },
  { id: 'mobile-continuation-ordinary', title: 'Mobile ordinary continuation liveness', viewport: 'mobile', state: 'ready' },
  { id: 'mobile-continuation-global', title: 'Mobile Global continuation liveness', viewport: 'mobile', state: 'ready' },
] as const satisfies readonly {
  id: string;
  title: string;
  viewport: 'desktop' | 'mobile';
  state: 'ready' | 'loading' | 'error';
}[];

export type ProductConversationScenarioId = (typeof productConversationScenarioDefinitions)[number]['id'];

export interface ReminderFixture {
  reminders: import('../../generated/Reminder').Reminder[];
  awaitingAdmission: number;
  initialFailures?: number;
  rejectMutation?: boolean;
  failuresAfterFirstLoad?: number;
  advanceRevisionOnRefresh?: boolean;
}

interface ScenarioCommon {
  conversationList?: import('../../api').ProductConversationListRow[];
  initialEntry?: string;
  aliasFallbackNotFound?: boolean;
  sourceSnapshot?: ProductConversationSnapshotView;
  sourceIsGlobal?: boolean;
  initialDraft?: string;
  sendFailure?: 'before-acceptance' | 'after-acceptance' | 'unacknowledged';
  id: ProductConversationScenarioId;
  title: string;
  viewport: 'desktop' | 'mobile';
  state: 'ready' | 'loading' | 'error';
  /** Complete aligned latest-row projection emitted by the embedded ordinary SSE init. */
  alignedLatestMessages?: import('../../api').Message[];
  steeringMessages?: import('../../api').QueuedSteeringMessage[];
  latestConversationState?: import('../../api').ConversationState;
  /** A real cursor page returned only when the page requests snapshot.before. */
  /** Initial requests fail this many times, allowing the real Retry control to recover. */
  initialSnapshotFailures?: number;
  chain?: ChainView;
  snapshotError?: string;
  reminderFixture?: ReminderFixture;
  continuationJourney?: boolean;
  reviewProjectionQa?: boolean;
}

export type ProductConversationScenario = ScenarioCommon & (
  | { kind?: 'ordinary'; snapshot?: ProductConversationSnapshotView; olderSnapshot?: ProductConversationSnapshotView; olderPages?: Record<string, ProductConversationSnapshotView> }
  | { kind: 'coordinator'; snapshot: CoordinatorConversationSnapshotView; olderSnapshot?: CoordinatorConversationSnapshotView; olderPages?: Record<string, CoordinatorConversationSnapshotView> }
);

export type OrdinaryProductConversationScenario = Exclude<ProductConversationScenario, { kind: 'coordinator' }>;
export type GlobalProductConversationScenario = Extract<ProductConversationScenario, { kind: 'coordinator' }>;
