import { Link } from "react-router-dom";
import { useProductConversationList } from "../conversation/productConversationList";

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
