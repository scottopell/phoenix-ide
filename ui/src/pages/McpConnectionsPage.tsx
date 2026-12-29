import { Link } from 'react-router-dom';
import { ArrowLeft } from 'lucide-react';
import { McpStatusPanel } from '../components/McpStatusPanel';
import { McpConsumerAccess } from '../components/McpConsumerAccess';
import { Toast } from '../components/Toast';
import { useToast } from '../hooks/useToast';
import './McpConnectionsPage.css';

export function McpConnectionsPage() {
  const { toasts, dismissToast, showSuccess, showError } = useToast();

  return (
    <div id="app" className="list-page mcp-connections-page">
      <main id="main-area">
        <section className="view active">
          <div className="mcp-connections-content">
            <header className="mcp-connections-header">
              <h1>MCP connections</h1>
              <Link className="btn-secondary" to="/"><ArrowLeft size={15} aria-hidden="true" /> Conversations</Link>
            </header>
            <p>Manage the MCP servers configured on your Phoenix host. No conversation required.</p>
            <p>Signing in authorizes Phoenix with the provider. It doesn’t grant access that requires separate approval.</p>
            <p>The server’s row shows your next step and whether it is still connected.</p>
            <p><strong>Reload configuration</strong> reads the host configuration again and retries failed connections.</p>
            <McpStatusPanel management showToast={showSuccess} showError={showError} />
            <McpConsumerAccess />
          </div>
        </section>
      </main>
      <div aria-live="polite" aria-relevant="additions">
        <Toast messages={toasts} onDismiss={dismissToast} />
      </div>
    </div>
  );
}
