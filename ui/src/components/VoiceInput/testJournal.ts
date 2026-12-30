import type { Block, Journal, Segment, Take } from './journal';

const entries = new Map<string, { take: Take; blocks: Block[]; segments: Segment[] }>();
let failRemoval = false;
export const failNextRemoval = () => { failRemoval = true; };
export const resetJournals = () => { entries.clear(); failRemoval = false; };
export const recoverable = async (scope: string) => Array.from(entries.values())
  .filter(item => item.take.scope === scope).map(item => item.take);
export async function openJournal(take: Take, resume: boolean): Promise<Journal> {
  const record = resume ? entries.get(take.id) : { blocks: [] as Block[], segments: [] as Segment[], take };
  if (!record) throw new Error('Missing');
  const { blocks, segments } = record;
  return {
    append: async block => { entries.set(take.id, record); blocks.push(block); },
    lastSample: async () => blocks.reduce((n, block) => n + block.pcm.byteLength / 2, 0),
    read: async (first, end) => {
      const pcm = new Int16Array(end - first);
      for (const block of blocks) {
        const frames = new Int16Array(block.pcm);
        if (block.start >= end || block.start + frames.length <= first) continue;
        pcm.set(frames.subarray(Math.max(0, first - block.start), end - block.start), Math.max(0, block.start - first));
      }
      return pcm;
    },
    commit: async result => { segments.push(result); },
    results: async () => segments,
    close: async discard => {
      if (discard && failRemoval) { failRemoval = false; throw new Error('Synthetic deletion failure'); }
      if (discard) entries.delete(take.id);
    },
  };
}
