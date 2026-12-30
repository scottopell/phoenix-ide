// Mono hardware-rate frames in, 16 kHz little-endian PCM out. Accumulate
// fractional boundaries across render quanta (e.g. 44.1 kHz input).
class DictationPCM extends AudioWorkletProcessor {
  phase = 0;
  sum = 0;
  count = 0;
  bytes = new DataView(new ArrayBuffer(640));
  offset = 0;
  constructor() {
    super();
    this.port.onmessage = () => {
      this.finished = true;
      if (this.offset) this.port.postMessage(this.bytes.buffer.slice(0, this.offset));
      this.port.postMessage(null);
    };
  }
  process(inputs) {
    if (this.finished) return false;
    const samples = inputs[0]?.[0];
    if (!samples) return true;
    for (const sample of samples) {
      this.sum += sample;
      this.count++;
      this.phase += 16000;
      if (this.phase < sampleRate) continue;
      this.phase -= sampleRate;
      const value = Math.min(1, Math.max(-1, this.sum / this.count));
      this.bytes.setInt16(this.offset, Math.round(value * 32767), true);
      this.sum = this.count = 0;
      this.offset += 2;
      if (this.offset === this.bytes.byteLength) {
        const packet = this.bytes.buffer;
        this.port.postMessage(packet, [packet]);
        this.bytes = new DataView(new ArrayBuffer(640));
        this.offset = 0;
      }
    }
    return true;
  }
}
registerProcessor('dictation-pcm', DictationPCM);
