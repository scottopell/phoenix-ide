import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { cut } from './recording';
import { wavPart } from './journal';
import { openJournal as openTestJournal } from './testJournal';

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
    node.process([[new Float32Array(sampleRate / 100).fill(0.5)]]);
    node.port.onmessage();
    expect(postMessage.mock.calls[50]![0].byteLength).toBe(320);
    expect(postMessage.mock.calls[51]![0]).toBeNull();
    expect(node.process([[data]])).toBe(false);
  });
});


describe('pause-aware boundaries', () => {
  it('does not cut a phrase straddling the nominal 20s edge', () => {
    const audio = new Int16Array(25 * 16000).fill(400);
    audio.fill(0, 21 * 16000, 22 * 16000);
    const seam = cut(audio);
    expect(seam.uncertain).toBe(false);
    expect(seam.count).toBeGreaterThan(21 * 16000);
    expect(seam.count).toBeLessThan(22 * 16000);
  });
  it('marks a forced split for review and keeps the entire final short block', () => {
    expect(cut(new Int16Array(25 * 16000).fill(1000)).uncertain).toBe(true);
    expect(cut(new Int16Array(127))).toEqual({ count: 127, uncertain: false });
  });
});


it('exports little-endian WAV for a bounded saved range without deleting or retranscribing it', async () => {
  const db = await openTestJournal({ id: 'a', started: 1, scope: 'a', destination: { location: 'host', model: 'whisper-large-v3' } }, false);
  await db.append({ start: 0, pcm: new Int16Array([1, -200, 300, 4]).buffer });
  const wav = await wavPart(db, 1, 3);
  expect(wav.type).toBe('audio/wav');
  const view = new DataView(await wav.arrayBuffer());
  expect(view.byteLength).toBe(48);
  expect(view.getUint32(24, true)).toBe(16000);
  expect(view.getUint32(40, true)).toBe(4);
  expect(view.getInt16(44, true)).toBe(-200);
  expect(view.getInt16(46, true)).toBe(300);
  expect(await db.lastSample()).toBe(4);
  await expect(wavPart(db, 0, 300 * 16000 + 1)).rejects.toThrow();
  await db.close(true);
});
