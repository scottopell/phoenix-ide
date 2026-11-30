import { spawn } from 'node:child_process';
import { resolve } from 'node:path';
import type { Root } from 'mdast';
import type { MarkdownMode } from '../prepareMarkdown';

/** `spin` never returns; it exists to test this harness. */
type Call = [source: string, mode: MarkdownMode | 'spin'];
type Outcome =
  | { results: Root[] }
  | { hung: Call | null }
  | { failed: Call | null; error: string };

/** Runs prepareMarkdown outside the test process, so a parse that never returns
 *  is reported as the input that caused it instead of hanging the suite. */
export function prepareMarkdownKillable(calls: Call[], limitMs = 5000): Promise<Outcome> {
  return new Promise((done, fail) => {
    const child = spawn(process.execPath, [
      // Vitest runs from ui/; import.meta.url is not a file URL under happy-dom.
      resolve('src/components/__testutils__/killableMarkdownChild.mjs'),
    ], { stdio: ['pipe', 'pipe', 'pipe'] });
    let out = '';
    let err = '';
    child.stdout.setEncoding('utf8').on('data', (chunk: string) => { out += chunk; });
    child.stderr.setEncoding('utf8').on('data', (chunk: string) => { err += chunk; });
    child.on('error', fail);
    child.on('close', () => {
      try {
        done(JSON.parse(out) as Outcome);
      } catch {
        fail(new Error(`Markdown child produced no outcome: ${err || out}`));
      }
    });
    child.stdin.on('error', () => undefined); // reported by 'close'
    child.stdin.end(JSON.stringify({ calls, limitMs }));
  });
}
