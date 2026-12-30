import { models, type Destination } from './destination';

// Audio is indexed by first sample, results by exclusive end. A side effect
// (network or inference) never holds an IndexedDB transaction open.
export type Take = {
  id: string;
  scope: string;
  destination: Destination;
  started: number;
};
export type Segment = { start: number; end: number; text: string; uncertain: boolean };
export type Block = { start: number; pcm: ArrayBuffer };
export interface Journal {
  append(block: Block): Promise<void>;
  read(first: number, stop: number): Promise<Int16Array>;
  lastSample(): Promise<number>;
  results(): Promise<Segment[]>;
  commit(result: Segment): Promise<void>;
  close(discard: boolean): Promise<void>;
}

function open(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open('phoenix-dictation', 1);
    request.onupgradeneeded = () => {
      const db = request.result;
      db.createObjectStore('takes').createIndex('scope', 'scope');
      db.createObjectStore('blocks');
      db.createObjectStore('results');
    };
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const db = request.result;
      db.onversionchange = () => db.close();
      resolve(db);
    };
  });
}

function transaction<T>(db: IDBDatabase, stores: string[], mode: IDBTransactionMode,
  run: (tx: IDBTransaction) => IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(stores, mode);
    tx.onabort = () => reject(tx.error ?? new Error('Recording storage failed'));
    let request: IDBRequest<T>;
    try { request = run(tx); } catch (error) { tx.abort(); reject(error); return; }
    tx.oncomplete = () => resolve(request.result);
  });
}

export async function recoverable(scope: string): Promise<Take[]> {
  const db = await open();
  try {
    const takes: Take[] = await transaction(db, ['takes'], 'readonly', tx => tx.objectStore('takes').index('scope').getAll(scope));
    return takes.filter(t => typeof t.id === 'string' && t.scope === scope && (t.destination?.location === 'host' || t.destination?.location === 'mac')
      && Object.hasOwn(models, t.destination.model)).sort((a, b) => b.started - a.started);
  } finally { db.close(); }
}

export async function openJournal(take: Take, resume: boolean): Promise<Journal> {
  const db = await open();
  const { id } = take;
  let unlock!: () => void;
  const untilClosed = new Promise<void>(resolve => { unlock = resolve; });
  const range = IDBKeyRange.bound([id, 0], [id, Number.MAX_SAFE_INTEGER]);
  let released: Promise<void> | undefined;
  try {
    await new Promise<void>((resolve, reject) => {
      released = navigator.locks.request<void>(`phoenix-dictation:${id}`, { ifAvailable: true }, lock => {
        if (!lock) return reject(new Error('Recording open in another window'));
        resolve();
        return untilClosed;
      }).catch(reject);
    });
    if (resume) {
      const stored: Take | undefined = await transaction(db, ['takes'], 'readonly', tx => tx.objectStore('takes').get(id));
      if (!stored || stored.scope !== take.scope || stored.started !== take.started) throw new Error('Recording no longer available');
    }
  } catch (e) { unlock(); db.close(); throw e; }
  return {
    async append(block) {
      await transaction(db, ['takes', 'blocks'], 'readwrite', tx => {
        if (block.start === 0) tx.objectStore('takes').add(take, id);
        return tx.objectStore('blocks').add(block, [id, block.start]);
      });
    },
    async lastSample() {
      const cursor = await transaction(db, ['blocks'], 'readonly', tx => tx.objectStore('blocks').openCursor(range, 'prev'));
      if (!cursor) return 0;
      const last: Block = cursor.value;
      return last.start + last.pcm.byteLength / 2;
    },
    async read(first, stop) {
      // A block holds at most one second. Include the block containing first.
      const keys = IDBKeyRange.bound([id, Math.max(0, first - 15999)], [id, stop], false, true);
      const rows: Block[] = await transaction(db, ['blocks'], 'readonly', tx => tx.objectStore('blocks').getAll(keys));
      const result = new Int16Array(stop - first);
      let next = first;
      for (const row of rows) {
        if (row.start > next) throw new Error('Missing audio');
        const frames = new Int16Array(row.pcm);
        const from = Math.max(next - row.start, 0);
        const part = frames.subarray(from, Math.min(frames.length, stop - row.start));
        result.set(part, next - first);
        next += part.length;
      }
      if (next !== stop) throw new Error('Incomplete audio');
      return result;
    },
    results: () => transaction(db, ['results'], 'readonly', tx => tx.objectStore('results').getAll(range)),
    async commit(result) {
      await transaction(db, ['results'], 'readwrite', tx => tx.objectStore('results').add(result, [id, result.end]));
    },
    async close(discard) {
      try {
        if (discard) await transaction(db, ['takes', 'blocks', 'results'], 'readwrite', tx => {
          tx.objectStore('blocks').delete(range);
          tx.objectStore('results').delete(range);
          return tx.objectStore('takes').delete(id);
        });
      } finally { db.close(); unlock(); await released; }
    },
  };
}

// Bound an explicit export as well: browsers do not all support a streaming
// save picker. Each WAV is independently playable and covers one sample range.
export async function wavPart(db: Journal, start: number, end: number) {
  const frames = end - start;
  if (frames <= 0 || frames > 300 * 16000) throw new Error('Invalid range');
  const header = new DataView(new ArrayBuffer(44));
  header.setUint32(0, 0x52494646); // RIFF
  header.setUint32(4, 36 + frames * 2, true);
  header.setUint32(8, 0x57415645); // WAVE
  header.setUint32(12, 0x666d7420); // fmt
  header.setUint32(16, 16, true);
  header.setUint16(20, 1, true);
  header.setUint16(22, 1, true);
  header.setUint32(24, 16000, true);
  header.setUint32(28, 32000, true);
  header.setUint16(32, 2, true);
  header.setUint16(34, 16, true);
  header.setUint32(36, 0x64617461); // data
  header.setUint32(40, frames * 2, true);
  const parts = [header.buffer];
  for (let at = start; at < end; at += 20 * 16000) {
    parts.push((await db.read(at, Math.min(at + 20 * 16000, end))).slice().buffer);
  }
  return new Blob(parts, { type: 'audio/wav' });
}
