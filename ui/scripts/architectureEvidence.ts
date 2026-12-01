import { readFile } from 'node:fs/promises';
import { resolve, relative, isAbsolute } from 'node:path';

export type EvidenceAnchor = { path: string; symbol: string; line: number; excerpt: { startLine: number; text: string } };
export type EvidenceCard = {
  id: string; title: string; claim: string; qualification: string;
  implementation: EvidenceAnchor[]; contracts: EvidenceAnchor[]; tests: EvidenceAnchor[];
};

const text = (value: unknown): value is string => typeof value === 'string' && value.trim().length > 0;
const object = (value: unknown): value is Record<string, unknown> => !!value && typeof value === 'object' && !Array.isArray(value);

export async function loadEvidence(sourceDir: string): Promise<EvidenceCard[]> {
  const repoRoot = resolve(sourceDir, '../..');
  const input: unknown = JSON.parse(await readFile(resolve(sourceDir, 'evidence.json'), 'utf8'));
  if (!Array.isArray(input) || !input.length) throw new Error('Architecture evidence must be a nonempty array');
  const ids = new Set<string>();
  return Promise.all(input.map(async (card: unknown) => {
    if (!object(card) || !text(card.id) || !/^[a-z][a-z0-9-]*$/.test(card.id) || ids.has(card.id)
      || !text(card.title) || !text(card.claim) || !text(card.qualification)) {
      throw new Error('Invalid or duplicate architecture evidence card');
    }
    ids.add(card.id);
    const resolveAnchors = async (key: string) => {
      const anchors = card[key];
      if (!Array.isArray(anchors) || (key === 'implementation' && !anchors.length)) throw new Error(`Invalid ${card.id}.${key}`);
      return Promise.all(anchors.map(async (anchor: unknown) => {
        if (!object(anchor) || !text(anchor.path) || !text(anchor.symbol)) throw new Error(`Invalid anchor in ${card.id}`);
        const { path: sourcePath, symbol } = anchor;
        const path = resolve(repoRoot, sourcePath);
        if (isAbsolute(anchor.path) || relative(repoRoot, path).startsWith('..')) throw new Error(`Evidence path escapes repository: ${anchor.path}`);
        const lines = (await readFile(path, 'utf8')).split('\n');
        // Prefer a Rust declaration over an earlier call/import; other anchors use their first literal occurrence.
        const declaration = lines.findIndex((line) => /\b(fn|struct|enum|trait)\s/.test(line) && line.includes(symbol));
        const index = declaration >= 0 ? declaration : lines.findIndex((line) => line.includes(symbol));
        if (index < 0) throw new Error(`Missing evidence anchor: ${anchor.path} :: ${anchor.symbol}`);
        const start = Math.max(0, index - 3);
        return { path: anchor.path, symbol: anchor.symbol, line: index + 1, excerpt: { startLine: start + 1, text: lines.slice(start, index + 22).join('\n') } };
      }));
    };
    return {
      id: card.id, title: card.title, claim: card.claim, qualification: card.qualification,
      implementation: await resolveAnchors('implementation'),
      contracts: await resolveAnchors('contracts'), tests: await resolveAnchors('tests'),
    };
  }));
}

export function validateEvidenceLinks(svg: string, cards: EvidenceCard[]) {
  const ids = new Set(cards.map(({ id }) => `#evidence-${id}`));
  for (const match of svg.matchAll(/(?:xlink:href|href)="(#evidence-[^"]+)"/g)) {
    if (!ids.has(match[1]!)) throw new Error(`Broken diagram evidence reference: ${match[1]}`);
  }
}
