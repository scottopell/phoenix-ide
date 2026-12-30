import { openJournal, type Journal, type Take } from './journal';
import { control, submit } from './destination';

const second = 16_000;
const windowSize = 25 * second;

// Prefer a pause close to twenty seconds. If speech runs through the whole
// search window, mark the low-energy seam for review instead of guessing words.
export function cut(samples: Int16Array): { count: number; uncertain: boolean } {
  if (samples.length < windowSize) return { count: samples.length, uncertain: false };
  let quietStart = -1;
  let best = -1;
  let lowest = Infinity;
  let fallback = 20 * second;
  for (let i = 16 * second; i < windowSize; i += 320) {
    let sum = 0;
    for (let j = i; j < i + 320; j++) sum += samples[j]! ** 2;
    if (sum < lowest) { lowest = sum; fallback = i + 160; }
    if (sum <= 90 ** 2 * 320) {
      if (quietStart < 0) quietStart = i;
      if (i + 320 - quietStart >= 4800) {
        const middle = i + 320 - 2400;
        if (best < 0 || Math.abs(20 * second - middle) < Math.abs(20 * second - best)) best = middle;
      }
    } else quietStart = -1;
  }
  return { count: best < 0 ? fallback : best, uncertain: best < 0 };
}

export class Recording {
  private warming?: Promise<void>;
  private session: string | undefined;
  private sessionID() {
    return this.session ??= crypto.randomUUID();
  }
  private lifecycle: AbortController | undefined;

  prepare() {
    if (this.closed || this.sealed || !this.take.destination.reusable || this.lifecycle) return;
    this.lifecycle = new AbortController();
    const controller = this.lifecycle;
    const timeout = window.setTimeout(() => {
      if (this.lifecycle === controller) this.retire();
    }, 10_000);
    // Preparing is optional; a failed prewarm never disables capture or starts an upload.
    this.warming = control(this.take.destination, this.sessionID(), 'prepare', controller.signal)
      .catch(() => {}).finally(() => clearTimeout(timeout));
  }

  private retire() {
    const id = this.session;
    this.session = undefined;
    if (!this.take.destination.reusable || !id) return;
    this.lifecycle?.abort();
    this.lifecycle = undefined;
    const end = new AbortController();
    const timeout = window.setTimeout(() => end.abort(), 5000);
    void control(this.take.destination, id, 'end', end.signal).catch(() => {}).finally(() => clearTimeout(timeout));
  }

  private readonly store: Promise<Journal>;
  private writer: Promise<void>;
  private decoding: Promise<void> | undefined;
  private request: AbortController | undefined;
  private queued = 0;
  private frame = new Int16Array(second);
  private filled = 0;
  private saved = 0;
  private cursor = 0;
  private sealed = false;
  private closed = false;
  private previewFailed = false;
  private interrupted = false;
  private workerEpoch = 0;
  private text = '';
  private partial = '';
  private lastPreview = 0;
  private failedWrite = false;
  private failedOpen = false;
  private noSpeech = false;
  private unconfirmed: { blob: Blob; count: number; uncertain: boolean } | undefined;
  private closing?: Promise<void>;
  uncertain = false;
  storageFailure = false;

  constructor(readonly take: Take, private readonly onStorageError: () => void, resume = false) {
    this.store = openJournal(take, resume);
    this.writer = this.store.then(async db => {
      if (!resume) return;
      this.saved = await db.lastSample();
      for (const result of await db.results()) {
        if (result.start !== this.cursor || result.end <= result.start || result.end > this.saved) throw new Error('Recording incomplete');
        this.cursor = result.end;
        this.text = [this.text, result.text].filter(Boolean).join(' ');
        this.uncertain ||= result.uncertain;
      }
    }).catch(() => { this.failedOpen = true; this.failStorage(); });
  }

  async opened() {
    await this.writer;
    return !this.failedOpen;
  }
  get canMarkGap() { return this.noSpeech && !!this.unconfirmed; }
  get seconds() { return this.saved / second; }
  get elapsed() { return (this.saved + this.pending + this.filled) / second; }
  private pending = 0;

  resumeCapture() {
    if (this.closed || this.storageFailure) return false;
    this.sealed = false;
    return true;
  }
  get resumable() { return this.sealed && !this.closed && !this.storageFailure; }
  get processed() { return this.cursor / second; }
  get preview() { return this.text.slice(-210); }
  get tentative() { return this.partial; }
  get empty() { return this.saved + this.filled + this.queued === 0; }

  private failStorage() {
    if (this.storageFailure || (this.closed && !this.interrupted)) return;
    this.storageFailure = true;
    if (!this.closed) this.onStorageError();
  }

  append(packet: ArrayBuffer) {
    if (this.closed || this.sealed || this.storageFailure) return;
    const samples = new Int16Array(packet);
    for (let offset = 0; offset < samples.length && !this.storageFailure;) {
      const length = Math.min(second - this.filled, samples.length - offset);
      this.frame.set(samples.subarray(offset, offset + length), this.filled);
      this.filled += length;
      offset += length;
      if (this.filled === second) this.flush();
    }
  }

  private flush() {
    if (!this.filled || this.storageFailure) return;
    if (this.queued >= 4) { this.failStorage(); return; }
    const pcm = this.frame.slice(0, this.filled).buffer;
    this.filled = 0;
    this.pending += pcm.byteLength / 2;
    this.queued++;
    this.writer = this.writer.then(async () => {
      const db = await this.store;
      if (this.failedWrite || (this.closed && !this.interrupted)) return;
      await db.append({ start: this.saved, pcm });
      this.saved += pcm.byteLength / 2;
      if (this.closed || this.sealed || this.previewFailed || this.decoding || this.take.destination.location !== 'mac') return;
      if (this.saved - this.cursor >= windowSize) {
        this.decoding = this.decode(db, false, this.workerEpoch)
          .catch(() => { this.previewFailed = true; })
          .finally(() => { this.decoding = undefined; });
      } else if (this.saved - Math.max(this.lastPreview, this.cursor) >= 6 * second && !this.unconfirmed) {
        this.lastPreview = this.saved;
        this.decoding = this.previewTail(db, this.workerEpoch).catch(() => {
          this.partial = '';
        }).finally(() => { this.decoding = undefined; });
      }
    }).catch(() => { this.failedWrite = true; this.failStorage(); }).finally(() => { this.queued--; this.pending -= pcm.byteLength / 2; });
  }

  private async previewTail(db: Journal, epoch: number) {
    const destination = this.take.destination;
    if (destination.location !== 'mac') return;
    await this.warming;
    const samples = await db.read(this.cursor, this.saved);
    this.assertLive(epoch);
    if (this.sealed || !samples.some(v => Math.abs(v) > 100)) return;
    const controller = new AbortController();
    this.request = controller;
    const timer = window.setTimeout(() => controller.abort(), 10_000);
    try {
      const result = await submit(destination, new Blob([samples.slice().buffer]), controller.signal, this.sessionID());
      if (!this.sealed && epoch === this.workerEpoch && !this.closed && !controller.signal.aborted) {
        this.partial = result.text?.slice(-160) ?? '';
      }
    } finally { clearTimeout(timer); this.request = undefined; }
  }

  seal() {
    if (this.sealed) return;
    this.sealed = true;
    this.partial = '';
    this.flush();
  }

  pause() {
    this.seal();
    this.workerEpoch++;
    this.request?.abort();
    this.retire();
  }

  async finish(markGap = false) {
    this.seal();
    const epoch = this.workerEpoch;
    try {
      await this.writer;
      await this.decoding?.catch(() => {});
      this.assertLive(epoch);
      if (this.failedOpen || !this.saved) throw new Error('No saved audio');
      const store = await this.store;
      this.assertLive(epoch);
      this.decoding = this.decode(store, true, epoch, markGap);
      try { await this.decoding; } finally { this.decoding = undefined; }
      this.assertLive(epoch);
      return this.text;
    } finally {
      if (epoch === this.workerEpoch) this.retire();
    }
  }

  private assertLive(epoch: number) {
    if (this.closed || epoch !== this.workerEpoch) throw new Error('Cancelled');
  }

  private async decode(db: Journal, final: boolean, epoch: number, markGap = false) {
    await this.warming;
    while (this.saved > this.cursor) {
      this.assertLive(epoch);
      if (!final && (this.sealed || this.saved - this.cursor < windowSize)) return;
      if (!this.unconfirmed) {
        const samples = await db.read(this.cursor, Math.min(this.saved, this.cursor + windowSize));
        const { count, uncertain } = cut(samples);
        const blob = new Blob([samples.slice(0, count).buffer], { type: 'application/octet-stream' });
        this.unconfirmed = { blob, count, uncertain };
      }
      const { blob, count, uncertain } = this.unconfirmed;
      this.assertLive(epoch);
      const end = this.cursor + count;
      const skip = markGap && this.canMarkGap;
      markGap = false;
      let text: string;
      if (skip) {
        text = `[Review audio ${Math.floor(this.cursor / second)}–${Math.ceil(end / second)}s]`;
      } else {
        this.noSpeech = false;
        const controller = new AbortController();
        this.request = controller;
        const timer = window.setTimeout(() => controller.abort(), 60_000);
        try {
          const result = await submit(this.take.destination, blob, controller.signal, this.sessionID());
          this.assertLive(epoch);
          controller.signal.throwIfAborted();
          if (!result.text) {
            if (result.status !== 422) throw new Error('Retry segment');
            if (new Int16Array(await blob.arrayBuffer()).some(v => Math.abs(v) > 32)) {
              this.noSpeech = true;
              throw new Error('Unrecognized speech');
            }
            text = '';
          } else text = result.text;
        } finally { clearTimeout(timer); this.request = undefined; }
      }
      this.assertLive(epoch);
      await db.commit({ start: this.cursor, end, text, uncertain: uncertain || skip });
      this.noSpeech = false;
      this.cursor = end;
      this.partial = '';
      this.text = [this.text, text].filter(Boolean).join(' ');
      this.uncertain ||= uncertain || skip;
      this.unconfirmed = undefined;
    }
  }

  close(discard: boolean) {
    if (this.closing) return this.closing;
    this.interrupted = !discard;
    if (!discard) this.seal();
    this.closed = true;
    this.workerEpoch++;
    this.request?.abort();
    this.retire();
    this.closing = (async () => {
      await this.writer;
      await this.decoding?.catch(() => {});
      await (await this.store).close(discard);
    })();
    return this.closing;
  }
}
