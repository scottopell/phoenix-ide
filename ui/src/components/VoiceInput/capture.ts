import processor from './pcm.worklet.js?url&no-inline';

export const endpoint = '/api/dictation';
export const supported = () => typeof AudioContext !== 'undefined' && typeof AudioWorkletNode !== 'undefined' && window.isSecureContext !== false
  && typeof navigator.mediaDevices?.getUserMedia === 'function';

export class Capture {
  private context = new AudioContext();
  private stream?: MediaStream;
  private node?: AudioWorkletNode;
  private closed = false;
  constructor(private readonly save: (packet: ArrayBuffer) => void) {}
  readonly peaks = new Uint8Array(44);

  async start(interrupted: () => void) {
    const context = this.context;
    if (context.sampleRate < 16000) throw new Error('Unsupported sample rate');
    await Promise.all([
      context.resume(),
      context.audioWorklet.addModule(processor),
      navigator.mediaDevices.getUserMedia({ audio: true }).then(stream => {
        if (this.closed) { stream.getTracks().forEach(t => t.stop()); return; }
        this.stream = stream;
        for (const track of stream.getAudioTracks()) {
          track.onended = track.onmute = interrupted;
          if (track.muted || track.readyState === 'ended') throw new Error('Mic unavailable');
        }
      }),
    ]);
    if (this.closed || !this.stream) return;
    const source = context.createMediaStreamSource(this.stream);
    const node = new AudioWorkletNode(context, 'dictation-pcm', { channelCount: 1, channelCountMode: 'explicit' });
    this.node = node;
    node.onprocessorerror = interrupted;
    node.port.onmessage = ({ data }: MessageEvent<ArrayBuffer>) => {
      if (this.closed) return;
      this.save(data);
      const samples = new Int16Array(data);
      let peak = 0;
      for (const sample of samples) peak = Math.max(peak, Math.abs(sample));
      this.peaks.copyWithin(0, 1);
      this.peaks[this.peaks.length - 1] = Math.min(100, Math.sqrt(peak / 32768) * 140);

    };
    source.connect(node).connect(context.destination);
    context.onstatechange = () => { if (!this.closed && context.state !== 'running') interrupted(); };
  }

  release(): Promise<void> {
    if (this.closed) return Promise.resolve();
    this.closed = true;
    this.stream?.getTracks().forEach(track => {
      track.onended = track.onmute = null;
      track.stop();
    });
    this.context.onstatechange = null;
    const node = this.node;
    const dispose = () => {
      if (node) {
        node.port.onmessage = null;
        node.port.close();
        node.disconnect();
      }
      void this.context.close().catch(() => {});
    };
    if (!node) {
      dispose();
      return Promise.resolve();
    }
    return new Promise<void>(resolve => {
      const complete = () => { clearTimeout(timeout); dispose(); resolve(); };
      const timeout = setTimeout(complete, 250);
      node.port.onmessage = ({ data }: MessageEvent<ArrayBuffer | null>) => {
        if (data === null) complete();
        else this.save(data);
      };
      node.port.postMessage('flush');
    });
  }
}
