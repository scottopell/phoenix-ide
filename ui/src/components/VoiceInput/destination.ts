import { endpoint } from './capture';

export const models = {
  'whisper-large-v3-turbo': 'Whisper large-v3 Turbo',
  'whisper-large-v3': 'Whisper large-v3',
  'whisper-large-v3-turbo-gguf': 'Whisper Turbo (GGUF)',
  'cohere-transcribe-03-2026': 'Cohere Transcribe (English)',
} as const;
export type Model = keyof typeof models;
export type Destination = { model: Model; reusable?: boolean } & (
  { location: 'host' } | { location: 'mac'; configurationID?: string | undefined }
);
export const preference = 'phoenix:dictation:route:v1';
export function routeKey(route: Destination) { return `${route.location}:${route.model}`; }
export function routeLabel(route: Destination) {
  return `${route.location === 'mac' ? 'This Mac' : `Connected host (${window.location.host})`} · ${models[route.model]}`;
}
export function previousRoute(): Destination | undefined {
  try {
    const key = localStorage.getItem(preference);
    for (const location of ['host', 'mac'] as const) {
      for (const model of Object.keys(models) as Model[]) {
        if (routeKey({ location, model }) === key) return { location, model };
      }
    }
  } catch { /* Storage may be disabled. */ }
  return undefined;
}

function advertised(data: unknown): Model[] {
  if (!data || typeof data !== 'object' || !('models' in data) || !Array.isArray(data.models)) return [];
  const ids = new Set<unknown>(data.models);
  return (Object.keys(models) as Model[]).filter(id => ids.has(id));
}
function reusable(data: unknown, model: Model) {
  return !!data && typeof data === 'object' && 'reusable' in data && Array.isArray(data.reusable) && data.reusable.includes(model);
}
export async function available(signal: AbortSignal) {
  const response = await fetch(endpoint, { signal, mode: 'same-origin', redirect: 'error', cache: 'no-store' });
  if (!response.ok) return [];
  const data: unknown = await response.json();
  return advertised(data).map(model => ({ location: 'host' as const, model, reusable: reusable(data, model) }));
}

type MacWindow = Window & {
  __phoenixMacDeploymentGeneration?: string;
  webkit?: { messageHandlers?: { phoenixDictation?: { postMessage: (body: object) => Promise<unknown> } } };
};

function macChannel() {
  const app = window as MacWindow;
  const generation = app.__phoenixMacDeploymentGeneration;
  const channel = app.webkit?.messageHandlers?.phoenixDictation;
  if (!generation || !channel) return null;
  return (body: object) => channel.postMessage({ generation, ...body });
}

export async function macAvailable() {
  const result: unknown = await macChannel()?.({ kind: 'available', pinConfiguration: true });
  const configurationID = result && typeof result === 'object' && 'configurationID' in result && typeof result.configurationID === 'string'
    ? result.configurationID : undefined;
  return advertised(result).map(model => ({ location: 'mac' as const, model, configurationID, reusable: reusable(result, model) }));
}

async function waitForMac(reply: Promise<unknown>, signal: AbortSignal, stop: () => void) {
  signal.throwIfAborted();
  let abort: () => void;
  const cancelled = new Promise<never>((_, reject) => {
    abort = () => { reject(signal.reason); stop(); };
    signal.addEventListener('abort', abort, { once: true });
  });
  try { return await Promise.race([reply, cancelled]); }
  finally { signal.removeEventListener('abort', abort!); }
}

export async function control(destination: Destination, take: string, kind: 'prepare' | 'end', signal: AbortSignal) {
  if (!destination.reusable) return;
  if (destination.location === 'host') {
    await fetch(`${endpoint}?model=${destination.model}`, {
      method: 'POST', signal, mode: 'same-origin', redirect: 'error',
      headers: { 'X-Phoenix-Dictation-Take': take, 'X-Phoenix-Dictation-Action': kind },
    });
  } else {
    const channel = macChannel();
    if (!channel) return;
    const base = { take, model: destination.model, configurationID: destination.configurationID };
    const reply = channel({ ...base, kind });
    await waitForMac(reply, signal, () => {});
  }
}

export async function submit(destination: Destination, clip: Blob, signal: AbortSignal, take: string): Promise<{ status: number; text?: string }> {
  if (destination.location === 'host') {
    const response = await fetch(`${endpoint}?model=${destination.model}`, {
      method: 'POST', body: clip, mode: 'same-origin', redirect: 'error',
      headers: { 'Content-Type': 'application/octet-stream',
        ...(destination.reusable ? { 'X-Phoenix-Dictation-Take': take } : {}) }, signal,
    });
    if (!response.ok) return { status: response.status };
    const data: unknown = await response.json();
    if (!data || typeof data !== 'object' || !('text' in data) || typeof data.text !== 'string') return { status: 502 };
    return { status: 200, text: data.text.trim() };
  }
  const send = macChannel();
  if (!send) return { status: 503 };
  const id = crypto.randomUUID();
  const bytes = new Uint8Array(await clip.arrayBuffer());
  signal.throwIfAborted();
  const chunks: string[] = [];
  for (let i = 0; i < bytes.length; i += 16384) {
    chunks.push(String.fromCharCode(...bytes.subarray(i, i + 16384)));
  }
  const cancel = () => { void send({ kind: 'cancel', id }).catch(() => {}); };
  signal.addEventListener('abort', cancel, { once: true });
  try {
    const text = await send({ kind: 'transcribe', id, take, model: destination.model, configurationID: destination.configurationID, pcm: btoa(chunks.join('')) });
    if (typeof text !== 'string') return { status: 503 };
    return text.trim() ? { status: 200, text: text.trim() } : { status: 422 };
  } finally {
    signal.removeEventListener('abort', cancel);
  }
}
