import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

describe('isolated audio worklet', () => {
  it.each([16000, 44100, 48000])('emits bounded 20ms little-endian mono packets at %i Hz', sampleRate => {
    const postMessage = vi.fn();
    const registerProcessor = vi.fn();
    runInNewContext(readFileSync('src/components/VoiceInput/pcm.worklet.js', 'utf8'), {
      sampleRate, registerProcessor, AudioWorkletProcessor: class { port = { postMessage }; },
    });
    const Processor = registerProcessor.mock.calls[0]![1];
    const node = new Processor();
    const data = new Float32Array(sampleRate).fill(0.5);
    for (let i = 0; i < data.length; i += 128) node.process([[data.subarray(i, i + 128)]]);
    expect(postMessage).toHaveBeenCalledTimes(50);
    const bytes = postMessage.mock.calls[0]![0];
    expect(bytes.byteLength).toBe(640);
    expect(new DataView(bytes).getInt16(0, true)).toBe(16384);
  });
});
