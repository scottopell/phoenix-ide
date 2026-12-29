import processor from './pcm.worklet.js?url&no-inline';

export const endpoint = '/api/dictation';
export const supported = () => typeof AudioContext !== 'undefined' && typeof AudioWorkletNode !== 'undefined' && window.isSecureContext !== false
  && typeof navigator.mediaDevices?.getUserMedia === 'function';

export class Capture {
  private context = new AudioContext();
  private stream?: MediaStream;
  private node?: AudioWorkletNode;
  private timer?: number;
  private closed = false;
  private packets: ArrayBuffer[] = [];
  private size = 0;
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
        this.timer = window.setTimeout(interrupted, 60_000);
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
      this.packets.push(data);
      this.size += data.byteLength;
      const samples = new Int16Array(data);
      let peak = 0;
      for (const sample of samples) peak = Math.max(peak, Math.abs(sample));
      this.peaks.copyWithin(0, 1);
      this.peaks[this.peaks.length - 1] = Math.min(100, Math.sqrt(peak / 32768) * 140);
      if (this.size >= 60 * 32000) interrupted();
    };
    source.connect(node).connect(context.destination);
    context.onstatechange = () => { if (!this.closed && context.state !== 'running') interrupted(); };
  }

  release(): Blob {
    this.closed = true;
    clearTimeout(this.timer);
    this.stream?.getTracks().forEach(track => {
      track.onended = track.onmute = null;
      track.stop();
    });
    if (this.node) {
      this.node.port.onmessage = null;
      this.node.port.close();
      this.node.disconnect();
    }
    this.context.onstatechange = null;
    void this.context.close().catch(() => {});
    const clip = new Blob(this.packets, { type: 'application/octet-stream' });
    this.packets = [];
    return clip;
  }
}
