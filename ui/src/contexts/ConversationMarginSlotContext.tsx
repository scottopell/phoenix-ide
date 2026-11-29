import { createContext, useContext, useState } from 'react';
import type { ReactNode } from 'react';
import type { ConversationMargin } from '../conversation/conversationPaneLayout';

/** The transcript's right margin column. `element` lives inside the
 *  transcript's scroll content, shares its vertical origin and height, and
 *  scrolls with message rows; consumers portal into it. `null` means the pane
 *  has no margin and consumers use their compact presentation. */
export type ConversationMarginSlot = { kind: ConversationMargin; element: HTMLElement } | null;

const SlotContext = createContext<ConversationMarginSlot>(null);
const PublishContext = createContext<((slot: ConversationMarginSlot) => void) | null>(null);

function OwnedProvider({ children }: { children: ReactNode }) {
  const [slot, setSlot] = useState<ConversationMarginSlot>(null);
  return (
    <PublishContext.Provider value={setSlot}>
      <SlotContext.Provider value={slot}>{children}</SlotContext.Provider>
    </PublishContext.Provider>
  );
}

/** Shares the enclosing page's slot when one exists, so a composer embedded in
 *  an aggregate page reads the margin of that page's transcript. */
export function ConversationMarginSlotProvider({ children }: { children: ReactNode }) {
  const inherited = useContext(PublishContext);
  return inherited ? <>{children}</> : <OwnedProvider>{children}</OwnedProvider>;
}

// eslint-disable-next-line react-refresh/only-export-components
export function useConversationMarginSlot(): ConversationMarginSlot {
  return useContext(SlotContext);
}

// eslint-disable-next-line react-refresh/only-export-components
export function usePublishConversationMarginSlot() {
  return useContext(PublishContext);
}
