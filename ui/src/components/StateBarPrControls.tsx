import { Link } from "react-router-dom";
import { useProductConversationList } from "../conversation/productConversationList";
import type { KeyboardEvent as ReactKeyboardEvent } from "react";

export function handleChoiceGroupKeyDown(
  event: ReactKeyboardEvent<HTMLElement>,
  selectIndex?: (index: number) => void,
) {
  if (!['ArrowDown', 'ArrowRight', 'ArrowUp', 'ArrowLeft', 'Home', 'End'].includes(event.key)) return;
  const options = Array.from(event.currentTarget.querySelectorAll<HTMLElement>('[role="radio"]:not([disabled]), [role="option"]:not([disabled])'));
  if (options.length === 0) return;
  const currentIndex = Math.max(0, options.indexOf(document.activeElement as HTMLElement));
  let nextIndex = currentIndex;
  if (event.key === 'ArrowDown' || event.key === 'ArrowRight') nextIndex = (currentIndex + 1) % options.length;
  if (event.key === 'ArrowUp' || event.key === 'ArrowLeft') nextIndex = (currentIndex - 1 + options.length) % options.length;
  if (event.key === 'Home') nextIndex = 0;
  if (event.key === 'End') nextIndex = options.length - 1;
  event.preventDefault();
  options[nextIndex]?.focus();
  if (nextIndex !== currentIndex) selectIndex?.(nextIndex);
}

export function StateBarMonitoredBadge({ productConversationId }: { productConversationId: string | undefined }) {
  const { rows } = useProductConversationList();
  const monitored = productConversationId !== undefined
    && rows.some((row) => row.product_conversation_id === productConversationId && row.monitored);
  if (!monitored) return null;
  return (
    <Link
      to="/global"
      className="statebar-monitored"
      title="Ember is monitoring this conversation and directs its work. Open Ember."
    >
      Ember is handling this
    </Link>
  );
}
