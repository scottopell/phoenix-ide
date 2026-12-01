// @vitest-environment node

import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join, resolve } from 'node:path';
import { afterEach, beforeEach, expect, it } from 'vitest';
import { buildGit, frontendSource, GIT_TIMEOUT_MS } from './viewReporterBuild';

let directory: string;
const originalPath = process.env.PATH;
beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), 'phoenix-build-git-'));
  process.env.PATH = `${directory}${delimiter}${originalPath}`;
});
afterEach(() => {
  process.env.PATH = originalPath;
  rmSync(directory, { recursive: true, force: true });
});
function fakeGit(body: string) {
  const path = join(directory, 'git');
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
}

it('accepts a git status slower than one second in a production build', () => {
  fakeGit('if [ "$1" = status ]; then sleep 1.5; else echo abc; fi');
  expect(frontendSource(directory, true)).toEqual({ revision: 'abc', dirty: false });
  expect(buildGit(['status'], directory)).toBe('');
}, 30_000);

it('bounds a hang', () => {
  expect(GIT_TIMEOUT_MS).toBeGreaterThanOrEqual(30_000);
  expect(GIT_TIMEOUT_MS).toBeLessThanOrEqual(120_000);
  fakeGit('exec sleep 30');
  expect(() => buildGit(['status'], directory, 100)).toThrow(expect.objectContaining({ code: 'ETIMEDOUT' }));
});

it.each(['rev-parse', 'status'])('a %s timeout fails a production build and only there', command => {
  fakeGit(`if [ "$1" = ${command} ]; then exec sleep 30; else echo abc; fi`);
  expect(() => frontendSource(directory, true, 2_000)).toThrow(/refusing a production build with unknown source/);
  expect(frontendSource(directory, false, 2_000)).toEqual({ revision: null, dirty: true });
}, 30_000);

it.each(['rev-parse', 'status'])('a slow %s leaves dev startup bounded by default', command => {
  fakeGit(`if [ "$1" = ${command} ]; then exec sleep 20; else echo abc; fi`);
  const started = performance.now();
  expect(frontendSource(directory, false)).toEqual({ revision: null, dirty: true });
  expect(performance.now() - started).toBeLessThan(10_000);
}, 30_000);

it('a source without Git history keeps reporting an unknown dirty source', () => {
  fakeGit('exit 128');
  expect(frontendSource(directory, true)).toEqual({ revision: null, dirty: true });
});

it('the Vite config uses the bounded lookup and treats a production environment as production', () => {
  const config = readFileSync(resolve(process.cwd(), 'vite.config.ts'), 'utf8');
  expect(config).toContain("frontendSource(__dirname, process.env.NODE_ENV === 'production')");
  expect(config).not.toContain('execFileSync');
});
