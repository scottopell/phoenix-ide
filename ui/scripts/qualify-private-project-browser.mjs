import { writeFile, rename, access } from 'node:fs/promises';
import { chromium } from 'playwright';
import { runProjectsOwnedJourney } from './projects-owned-journey.mjs';

const { PROJECT_BROWSER_URL: baseURL, PROJECT_GIT_ROOT: gitRoot, PROJECT_SHARED_ROOT: sharedRoot, PROJECT_FUTURE_SHARED_ROOT: futureSharedRoot } = process.env;
if (!baseURL || !gitRoot || !sharedRoot || !futureSharedRoot) throw new Error('missing qualification inputs');
const deadline = Date.now() + 120_000;
for (;;) {
  try {
    if ((await fetch(`${baseURL}/version`, { signal: AbortSignal.timeout(2_000) })).ok) break;
  } catch { /* server has not bound yet */ }
  if (Date.now() >= deadline) throw new Error('qualification server did not start');
  await new Promise(resolve => setTimeout(resolve, 250));
}
const browser = await chromium.launch({ headless: true });
try {
  const replaceAfterAccepted = async (ids) => {
    const request = process.env.PROJECT_BROWSER_RESTART_REQUEST;
    const ready = process.env.PROJECT_BROWSER_RESTART_READY;
    if (!request || !ready) throw new Error('missing restart handshake paths');
    await writeFile(`${request}.tmp`, JSON.stringify(ids), { mode: 0o600, flag: 'wx' });
    await rename(`${request}.tmp`, request);
    const deadline = Date.now() + 120_000;
    while (Date.now() < deadline) {
      try { await access(ready); return; } catch { await new Promise(resolve => setTimeout(resolve, 100)); }
    }
    throw new Error('replacement server readiness timed out');
  };
  const result = await runProjectsOwnedJourney({ browser, baseURL, gitRoot, sharedRoot, futureSharedRoot, env: process.env, replaceAfterAccepted });
  if (!process.env.PROJECT_BROWSER_RECEIPT) throw new Error('missing private receipt path');
  await writeFile(process.env.PROJECT_BROWSER_RECEIPT, JSON.stringify(result), { mode: 0o600, flag: 'wx' });
} finally {
  await browser.close();
}
