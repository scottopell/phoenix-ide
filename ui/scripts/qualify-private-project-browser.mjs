import { chromium } from 'playwright';
import { runProjectsOwnedJourney } from './projects-owned-journey.mjs';

const { PROJECT_BROWSER_URL: baseURL, PROJECT_GIT_ROOT: gitRoot, PROJECT_SHARED_ROOT: sharedRoot } = process.env;
if (!baseURL || !gitRoot || !sharedRoot) throw new Error('missing qualification inputs');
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
  await runProjectsOwnedJourney({ browser, baseURL, gitRoot, sharedRoot, env: process.env });
  console.log('PRIVATE_PROJECT_BROWSER_JOURNEY_PASSED');
} finally {
  await browser.close();
}
