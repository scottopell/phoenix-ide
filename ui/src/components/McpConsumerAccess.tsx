import { useId, useState, type FormEvent } from 'react';
import { api } from '../api';

export function McpConsumerAccess() {
  const fields = useId();
  const [named, setNamed] = useState(false);
  const [check, setCheck] = useState<{ kind: 'idle' | 'checking' } | { kind: 'result'; message: string; expired: boolean }>({ kind: 'idle' });

  async function inspect(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (check.kind === 'checking') return;
    const inputs = new FormData(event.currentTarget);
    setCheck({ kind: 'checking' });
    try {
      const product = named ? String(inputs.get('product') ?? '').trim() : undefined;
      const result = await api.getMcpConsumerStatus(String(inputs.get('slot') ?? '').trim(), String(inputs.get('tool') ?? '').trim(), product);
      setCheck({ kind: 'result', message: result.message, expired: result.saved_expiry === 'expired' });
    } catch (error) {
      setCheck({ kind: 'result', expired: false, message: error instanceof Error ? error.message : 'Couldn’t check local tool access.' });
    }
  }

  return (
    <details>
      <summary>Check local tool access</summary>
      <p id="mcp-local-tool-access">This checks one ordinary or named Coordinator tool without contacting its provider.</p>
      <p><strong>Broker clients:</strong> use the client’s local check for its exact source and tool. A pass verifies local approval for that source, not provider access. An expired or refused result means the client must withhold cached data, even if the connection says Connected.</p>
      <form onSubmit={inspect} onChange={() => setCheck({ kind: 'idle' })}>
        <fieldset disabled={check.kind === 'checking'}>
          <label htmlFor={`${fields}-kind`}>Consumer</label>{' '}
          <select id={`${fields}-kind`} value={named ? 'named' : 'ordinary'} onChange={event => setNamed(event.target.value === 'named')}>
            <option value="ordinary">Ordinary chat</option>
            <option value="named">Named Coordinator</option>
          </select>{' '}
          {named && <><label htmlFor={`${fields}-product`}>Coordinator product ID</label>{' '}
            <input id={`${fields}-product`} name="product" maxLength={256} required />{' '}</>}
          <label htmlFor={`${fields}-slot`}>Connection name</label>{' '}
          <input id={`${fields}-slot`} name="slot" maxLength={256} required />{' '}
          <label htmlFor={`${fields}-tool`}>Tool name</label>{' '}
          <input id={`${fields}-tool`} name="tool" maxLength={256} required />{' '}
          <button className="btn-secondary" type="submit">Check access</button>
        </fieldset>
        <div role="status">
          {check.kind === 'checking' && 'Checking local access…'}
          {check.kind === 'result' && <>{check.message}{check.expired && <div>Saved login: expired.</div>}</>}
        </div>
      </form>
    </details>
  );
}
