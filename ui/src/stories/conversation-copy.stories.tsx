import { ConversationList } from '../components/ConversationList';
import { getProductConversationScenario, ProductConversationFixture } from '../fixtures/productConversation';
import type { ProductConversationListRow } from '../api';
import { composerConversation } from '../testFixtures/composerConversations';

export function CopyLink() {
  const scenario = getProductConversationScenario('desktop-multi-segment-qa-work');
  if (!scenario.snapshot) throw new Error('Copy fixture requires a snapshot');
  const params = new URLSearchParams(window.location.search);
  const title = params.has('longTitle')
    ? 'A desktop conversation about preserving the full conversation title when resizing the message viewer, including how the copy menu should behave in archived conversations and when coming back to a narrow split pane'
    : params.has('shortTitle') ? 'A' : params.has('renamed') ? 'Renamed conversation' : 'Original conversation';
  const slug = title.toLowerCase().replaceAll(' ', '-');
  const id = '12345678-1234-4234-8234-123456789abc';
  const snapshot = {
    ...scenario.snapshot,
    product_conversation_id: id,
    canonical_route: `/c/${slug}`,
    presentation: { ...scenario.snapshot.presentation, display_name: title },
  };
  const row: ProductConversationListRow = {
    product_conversation_id: id,
    canonical_route: snapshot.canonical_route,
    canonical_root: { transcript_row_id: 'row-root', slug: null, title },
    latest_transcript_row_id: snapshot.latest_transcript_row_id,
    lifecycle: { state: 'open', close_action: { availability: 'available' } },
    updated_at: snapshot.updated_at,
    presentation: snapshot.presentation,
    read_state: { state: 'read' },
    cached_pr: null,
    monitored: false,
    question_with_coordinator_since: null,
    attention: null,
    work_in_flight: false,
  };
  return (
    <ProductConversationFixture scenario={{ ...scenario, snapshot, conversationList: [row] }}>
      <aside style={{ position: 'fixed', zIndex: 20, width: 265, left: 0, top: 120 }}>
        <ConversationList productConversations={[row]} showArchived={false} onToggleArchived={() => {}}
          onNewConversation={() => {}} sidebarMode />
      </aside>
    </ProductConversationFixture>
  );
}

export function EmberReferences() {
  const scenario = getProductConversationScenario('global-lazy-history');
  return <ProductConversationFixture scenario={{
    ...scenario,
    conversationList: [
      composerConversation('12345678-1234-4234-8234-123456789abc', 'Release readiness'),
      composerConversation('fedcba98-7654-4321-8321-fedcba987654', 'Release readiness /rollout'),
    ],
  }} />;
}
