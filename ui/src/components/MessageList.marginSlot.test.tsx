import { render } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { expect, it, vi } from 'vitest';
import { ConversationProvider } from '../conversation';
import { FocusScopeProvider } from '../hooks/useFocusScope';
import { MessageList } from './MessageList';

// The real VirtualTranscript: MessageList.test.tsx replaces it with a passthrough.
it('threads the margin slot into the transcript scroll content', () => {
  const { container } = render(
    <MemoryRouter><FocusScopeProvider><ConversationProvider>
      <MessageList
        streamingRequestId={null} messages={[]} pendingMessages={[]} convState={{ type: 'idle' }}
        onRetry={vi.fn()} onOpenFile={undefined} conversationId="conv-margin"
        marginSlot={<div data-testid="margin-slot" />}
        transcriptPositioning={{ kind: 'idle', view: { conversationId: 'conv-margin', generation: 1, transcriptGeneration: 1 } }}
      />
    </ConversationProvider></FocusScopeProvider></MemoryRouter>,
  );
  expect(container.querySelector('#messages > .virtual-transcript__inner > [data-testid="margin-slot"]')).not.toBeNull();
});
