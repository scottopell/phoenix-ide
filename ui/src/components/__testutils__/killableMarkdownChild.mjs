// Child process entry for killableMarkdown.ts. The parse runs in a worker thread;
// the main thread only watches it, so a parse that never returns cannot outlive
// this process even when the test runner that started it is gone.
import { readFileSync, writeSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { Worker, isMainThread, parentPort, workerData } from 'node:worker_threads';

if (isMainThread) {
  const { calls, limitMs } = JSON.parse(readFileSync(0, 'utf8'));
  const progress = new Int32Array(new SharedArrayBuffer(4));
  const finish = (outcome) => {
    const bytes = Buffer.from(JSON.stringify(outcome));
    for (let sent = 0; sent < bytes.length;) {
      try {
        sent += writeSync(1, bytes, sent);
      } catch (error) {
        if (error.code !== 'EAGAIN') throw error;
      }
    }
    // A worker stuck in native code ignores terminate() and exit().
    process.kill(process.pid, 'SIGKILL');
  };
  let current = 0;
  let since = performance.now();
  // Loading the modules is also bounded, with extra room for a busy host.
  let limit = limitMs + 20_000;
  setInterval(() => {
    const index = Atomics.load(progress, 0);
    if (index !== current) {
      current = index;
      since = performance.now();
      limit = limitMs;
    } else if (performance.now() - since > limit) finish({ hung: calls[current - 1] ?? null });
  }, 20);
  const worker = new Worker(new URL(import.meta.url), { workerData: { calls, progress } });
  worker.on('message', (results) => finish({ results }));
  worker.on('error', (error) => finish({ failed: calls[Atomics.load(progress, 0) - 1] ?? null, error: String(error) }));
} else {
  registerHooks({
    resolve(specifier, context, next) {
      // Bundler-style extensionless imports; Node strips the types itself.
      return next(/^\.{1,2}\/(?!.*\.ts$)/.test(specifier) && !context.parentURL?.includes('/node_modules/') ? `${specifier}.ts` : specifier, context);
    },
  });
  const { prepareMarkdown } = await import('../prepareMarkdown.ts');
  const { calls, progress } = workerData;
  const results = calls.map(([source, mode], index) => {
    Atomics.store(progress, 0, index + 1);
    while (mode === 'spin');
    return prepareMarkdown(source, mode);
  });
  parentPort.postMessage(results);
}
