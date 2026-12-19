import { useState } from 'react';
import { Link } from 'react-router-dom';
import { ArrowLeft } from 'lucide-react';
import { McpStatusPanel } from '../components/McpStatusPanel';
import './McpConnectionsPage.css';

export function McpConnectionsPage() {
  const [notice, setNotice] = useState<{ message: string; error: boolean } | null>(null);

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
            <p>Signing in connects Phoenix to the server. It does not grant Ember access or change which tools are enabled in conversations.</p>
            <p>Finish sign-in in the provider tab, then return here to check the connection. Use <strong>Refresh status</strong> to check immediately.</p>
            <p><strong>Reload configuration</strong> reads the host configuration again and retries failed connections.</p>
            <McpStatusPanel management
              showToast={message => setNotice({ message, error: false })}
              showError={message => setNotice({ message, error: true })} />
            {notice && <p role={notice.error ? 'alert' : 'status'}>{notice.message}</p>}
          </div>
        </section>
      </main>
    </div>
  );
}
