import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdir, writeFile } from 'node:fs/promises';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const out = 'qa-artifacts/mcp-connections';
const provider = 'https://mcp-auth.example.invalid';
const echoedSecret = 'synthetic-provider-secret';
const slot = { name: 'Demo reports', transport: 'http', auth: 'oauth', enabled: false, tool_count: 0, tools: [] };
const oauth = (redirectUri) => ({ ...slot, state: 'unauthorized', pending_oauth_url: `${provider}/authorize?${new URLSearchParams({ redirect_uri: redirectUri })}` });
const external = oauth('https://phoenix.example.invalid/api/mcp/oauth/callback');
const loopback = oauth('http://localhost:9876/callback');
const replacementPath = `/api/mcp/servers/${encodeURIComponent(slot.name)}/reauthorize`;
const attemptId = '00000000-0000-4000-8000-000000000001';
const otherAttemptId = '00000000-0000-4000-8000-000000000002';
const predecessor = '00000000-0000-4000-8000-000000000003';
const replaceable = {
  ...slot, enabled: true, state: 'ready', tool_count: 1, tools: ['report'],
  can_reauthorize: true, replacement_predecessor: predecessor, ready_reauthorization_status: 'no_pending_attempt',
};
const pendingReplacement = id => ({
  ...replaceable, can_reauthorize: false, ready_reauthorization_status: 'pending', ready_reauthorization_attempt_id: id,
});
const checks = [];
await mkdir(out, { recursive: true });
await writeFile(`${out}/source.txt`, execFileSync('git', ['rev-parse', 'HEAD']));

const server = await createServer({
  server: { host: '127.0.0.1', port: 0, hmr: false },
  plugins: [{
    name: 'mcp-connections-fixture-transport',
    configureServer(vite) {
      vite.middlewares.use('/api/product-conversations/events', (_req, res) => {
        res.writeHead(200, { 'Content-Type': 'text/event-stream' });
        const list = { product_conversations: [], coordinator: null, history_count: 0 };
        res.write(`event: product_conversations_snapshot\ndata: ${JSON.stringify({ sequence_id: 1, list })}\n\n`);
      });
    },
  }],
});
try {
  await server.listen();
  const base = `http://127.0.0.1:${server.httpServer.address().port}`;
  const browser = await chromium.launch();
  try {
    for (const [label, options] of [
      ['desktop', { viewport: { width: 1440, height: 900 } }],
      ['mobile', { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true }],
    ]) {
      const context = await browser.newContext({ ...options, serviceWorkers: 'block' });
      try {
        let authenticated = false;
        let status = [label === 'mobile' ? loopback : external];
        let statusReads = 0;
        let resultReads = 0;
        let holdResult;
        let notifyHeldResult;
        let reloads = 0;
        let denied = true;
        let replacementOutcome = null;
        const unexpectedApiMutations = [];
        await context.route('**/*', async route => {
          const url = new URL(route.request().url());
          if (url.origin === provider && url.pathname === '/authorize') {
            const referer = route.request().headers().referer;
            return route.fulfill({ contentType: 'text/html', body: referer
              ? '<h1>Unexpected referrer</h1>'
              : `<h1>Synthetic provider</h1><a href="${base}/api/mcp/oauth/callback">Finish synthetic sign-in</a>` });
          }
          if (url.origin !== base) return route.abort();
          const pathname = url.pathname;
          const method = route.request().method();
          if (!pathname.startsWith('/api/')) return route.continue();
          if (pathname === '/api/auth/status') return route.fulfill({ json: { auth_required: true, authenticated } });
          if (pathname === '/api/product-conversations/events') return route.continue();
          if (pathname === '/api/conversations') return route.fulfill({ json: { conversations: [] } });
          if (pathname === '/api/mcp/status' && method === 'GET') {
            statusReads++;
            return status === null ? route.fulfill({ status: 503 }) : route.fulfill({ json: status });
          }
          if (pathname === replacementPath && method === 'POST' && replacementOutcome !== null) {
            assert.deepEqual(route.request().postDataJSON(), { replace_predecessor: predecessor });
            status = [pendingReplacement(attemptId)];
            return route.fulfill({ json: { authorization_url: external.pending_oauth_url, attempt_id: attemptId } });
          }
          if (pathname === `${replacementPath}/result` && method === 'GET' && replacementOutcome !== null) {
            resultReads++;
            const result = url.searchParams.get('attempt_id') === attemptId ? replacementOutcome : 'unverified';
            if (holdResult) {
              notifyHeldResult();
              await holdResult;
            }
            return route.fulfill({ headers: { 'cache-control': 'no-store' }, json: { status: result } });
          }
          if (pathname === '/api/mcp/reload' && method === 'POST') {
            reloads++;
            status = [external];
            return route.fulfill({ json: { added: [], removed: [], restarted: [slot.name], unchanged: [], failed: [] } });
          }
          if (pathname === '/api/mcp/oauth/callback' && method === 'GET' && route.request().isNavigationRequest()) {
            status = [{ ...slot, state: denied ? 'failed' : 'connecting', ...(denied ? { last_error: `Provider declined sign-in and echoed ${echoedSecret}` } : {}) }];
            return route.fulfill({ contentType: 'text/html', body: `<h1>${denied ? 'Synthetic callback denied' : 'Synthetic callback accepted'}</h1>` });
          }
          if (method !== 'GET' && method !== 'HEAD') unexpectedApiMutations.push(`${method} ${pathname}`);
          return route.fulfill({ status: 404, json: {} });
        });
        const page = await context.newPage();
        page.setDefaultTimeout(15_000);
        if (label === 'desktop') {
          // Pause before app scripts register timers so only the explicit steps below can poll.
          await page.clock.install({ time: new Date('2026-01-01T00:00:00Z') });
          await page.clock.pauseAt(new Date('2026-01-01T00:01:00Z'));
        }
        const title = page.getByRole('heading', { name: 'MCP connections' });
        const signIn = page.getByRole('link', { name: /Sign in to Demo reports/ });
        const refresh = page.getByRole('button', { name: 'Refresh status' });
        const loopbackHint = page.getByText(/browser on the computer running Phoenix/);
        await page.goto(`${base}/settings/mcp`);
        await page.getByPlaceholder('Password').waitFor();
        assert.equal(statusReads, 0, 'owner status is not requested by the login screen');
        authenticated = true;
        await page.goto(base);
        await page.getByText('No Open conversations', { exact: true }).waitFor();
        await page.getByRole('button', { name: 'Settings', exact: true }).click();
        await page.getByRole('button', { name: /MCP connections/ }).click();
        await page.waitForURL(`${base}/settings/mcp`);
        await title.waitFor();
        await page.reload();
        await signIn.waitFor();
        assert.equal(new URL(await signIn.getAttribute('href')).searchParams.get('redirect_uri'),
          label === 'mobile' ? 'http://localhost:9876/callback' : 'https://phoenix.example.invalid/api/mcp/oauth/callback');
        if (label === 'mobile') await loopbackHint.waitFor();
        else assert.equal(await loopbackHint.count(), 0);
        await page.getByText(/doesn.t grant access that requires separate approval/).waitFor();
        await page.getByText('Server disabled').waitFor();
        const hasOverflow = await page.locator('#main-area').evaluate(main =>
          document.documentElement.scrollWidth > window.innerWidth || main.scrollWidth > main.clientWidth);
        assert.equal(hasOverflow, false, `${label} MCP page has no horizontal overflow`);
        await page.screenshot({ path: `${out}/${label}-sign-in.png` });

        if (label === 'desktop') {
          const waitForStatusRead = () => page.waitForRequest(request =>
            request.url() === `${base}/api/mcp/status` && request.method() === 'GET');
          const refreshStatus = () => Promise.all([waitForStatusRead(), refresh.click()]);
          const complete = async (heading) => {
            const [tab] = await Promise.all([context.waitForEvent('page'), signIn.click()]);
            await tab.getByRole('heading', { name: 'Synthetic provider' }).waitFor();
            assert.equal(await tab.evaluate(() => window.opener === null), true);
            await tab.getByRole('link', { name: 'Finish synthetic sign-in' }).click();
            await tab.getByRole('heading', { name: heading }).waitFor();
            await tab.close();
          };
          await complete('Synthetic callback denied');
          await refreshStatus();
          const retryGuidance = page.getByText(/check the MCP configuration.*reload configuration/i);
          await retryGuidance.waitFor();
          assert.equal(await page.getByText(echoedSecret).count(), 0);
          const row = page.getByRole('button', { name: /Demo reports.*Server disabled/ });
          await row.click();
          await retryGuidance.nth(1).waitFor();
          assert.equal(await page.getByText(echoedSecret).count(), 0);
          await row.click();
          assert.equal(await signIn.count(), 0);
          await page.screenshot({ path: `${out}/desktop-denial.png` });
          await page.getByRole('button', { name: 'Reload configuration' }).click();
          await signIn.waitFor();
          assert.equal(reloads, 1);

          denied = false;
          await complete('Synthetic callback accepted');
          await refreshStatus();
          await page.getByText('connecting', { exact: true }).waitFor();
          assert.equal(await signIn.count(), 0);
          status = [{ ...slot, state: 'ready', tool_count: 1, tools: ['report'] }];
          await Promise.all([waitForStatusRead(), page.clock.fastForward(3000)]);
          await page.getByText('Connected · 1 tool', { exact: true }).waitFor();
          await page.getByText('Server disabled').waitFor();
          await page.screenshot({ path: `${out}/desktop-connected.png` });

          const replacementRow = page.locator('.mcp-server-item').filter({
            has: page.getByRole('button', { name: /Demo reports.*Server enabled/ }),
          });
          const saved = replacementRow.getByText(/Sign-in complete\. Phoenix saved the new login\./);
          const review = replacementRow.getByText(/Review any separate tool approvals/);
          const captureReplacement = async name => {
            assert.doesNotMatch(await replacementRow.innerText(), /00000000-0000-4000-8000-|synthetic-provider-secret/);
            await replacementRow.screenshot({ path: `${out}/desktop-replacement-${name}.png` });
          };
          for (const [name, outcome, next] of [
            ['saved', 'saved', replaceable],
            ['mismatched', 'saved', pendingReplacement(otherAttemptId)],
            ['rechecked', 'saved', replaceable],
            ['unverified', 'unverified', replaceable],
          ]) {
            replacementOutcome = 'unverified';
            status = [replaceable];
            await page.reload();
            await replacementRow.getByRole('button', { name: 'Sign in again to Demo reports' }).click();
            await replacementRow.getByRole('button', { name: 'Prepare replacement link' }).click();
            const continueLink = replacementRow.getByRole('link', { name: /^Continue to .* for Demo reports/ });
            const [providerTab] = await Promise.all([context.waitForEvent('page'), continueLink.click()]);
            try {
              await providerTab.getByRole('heading', { name: 'Synthetic provider' }).waitFor();
              const reopen = replacementRow.getByRole('link', { name: /^Reopen .* for Demo reports/ });
              await reopen.waitFor();
              assert.equal(await saved.count(), 0);
              assert.equal(await review.count(), 0);
              if (name === 'saved') await captureReplacement('pending');

              status = [next];
              replacementOutcome = outcome;
              const returnToPhoenix = async () => {
                // Chromium headless may treat both tabs as focused.
                await page.evaluate(() => {
                  window.__mcpFixtureReturned = false;
                  window.addEventListener('focus', () => { window.__mcpFixtureReturned = true; }, { once: true });
                });
                await page.bringToFront();
                await page.evaluate(() => {
                  if (!window.__mcpFixtureReturned) window.dispatchEvent(new Event('focus'));
                });
              };
              const superseded = replacementRow.getByRole('status').filter({ hasText: 'This sign-in was superseded.' });
              if (name === 'mismatched') {
                await returnToPhoenix();
                await superseded.waitFor();
              } else {
                const isExactResult = request => {
                  const url = new URL(request.url());
                  return url.origin === base && url.pathname === `${replacementPath}/result`
                    && request.method() === 'GET' && url.searchParams.get('attempt_id') === attemptId;
                };
                const response = page.waitForResponse(response => isExactResult(response.request()));
                let rechecked;
                if (name === 'saved' || name === 'rechecked') {
                  const before = resultReads;
                  const { promise, resolve } = Promise.withResolvers();
                  const entered = Promise.withResolvers();
                  notifyHeldResult = entered.resolve;
                  holdResult = promise;
                  try {
                    await Promise.all([page.waitForRequest(isExactResult), returnToPhoenix()]);
                    await entered.promise;
                    if (name === 'rechecked') {
                      replacementOutcome = 'superseded';
                      const freshStatus = page.waitForResponse(response => response.url() === `${base}/api/mcp/status`);
                      // A second return must use fresh status, without restarting the held GET.
                      await page.clock.fastForward(1);
                      await returnToPhoenix();
                      await (await freshStatus).finished();
                      rechecked = page.waitForResponse(async response => isExactResult(response.request())
                        && (await response.json()).status === 'superseded');
                    }
                    for (let tick = 0; tick < 2; tick++) {
                      const polled = page.waitForResponse(response => response.url() === `${base}/api/mcp/status`);
                      await page.clock.fastForward(3000);
                      await (await polled).finished();
                    }
                    assert.equal(resultReads, before + 1, 'polls did not restart the in-flight result lookup');
                    assert.equal(await saved.count(), 0);
                  } finally {
                    resolve();
                    holdResult = undefined;
                  }
                } else {
                  await returnToPhoenix();
                }
                assert.deepEqual(await (await response).json(), { status: outcome });
                if (rechecked) {
                  assert.deepEqual(await (await rechecked).json(), { status: 'superseded' });
                  await superseded.waitFor();
                }
              }
              await reopen.waitFor({ state: 'hidden' });
              if (name === 'saved') {
                await saved.waitFor();
                await review.waitFor();
              } else {
                if (name === 'unverified') {
                  await replacementRow.getByRole('status').filter({ hasText: 'Phoenix couldn’t verify this sign-in result.' }).waitFor();
                }
                assert.equal(await saved.count(), 0);
                assert.equal(await review.count(), 0);
              }
              assert.equal(await continueLink.count(), 0);
              await captureReplacement(name);
              if (name === 'saved') {
                await replacementRow.getByRole('link', { name: 'Check local tool access' }).click();
                await page.getByLabel('Tool name').waitFor();
                status = [pendingReplacement(otherAttemptId)];
                await Promise.all([waitForStatusRead(), page.clock.fastForward(3000)]);
                await superseded.waitFor();
                status = [replaceable];
                await Promise.all([waitForStatusRead(), page.clock.fastForward(3000)]);
                await replacementRow.getByRole('button', { name: 'Sign in again to Demo reports' }).waitFor();
                assert.equal(await superseded.count(), 1);
                assert.equal(await saved.count(), 0);
                assert.equal(await review.count(), 0);
                await captureReplacement('superseded');
              }
            } finally {
              await providerTab.close();
            }
          }
          replacementOutcome = null;

          status = null;
          await refreshStatus();
          await page.getByText(/Could not refresh MCP status/).waitFor();
          status = [];
          await refreshStatus();
          await page.getByText(/No MCP servers reported/).waitFor();
        }
        await page.getByRole('link', { name: 'Conversations', exact: true }).click();
        await page.waitForURL(`${base}/`);
        assert.equal(reloads, label === 'desktop' ? 1 : 0);
        assert.deepEqual(unexpectedApiMutations, []);
        checks.push(label === 'desktop'
          ? 'desktop: owner login gate, Settings navigation, direct reload, isolated synthetic provider, denial without echoed secret, reload/retry, accepted callback, manual refresh to connecting, poll to ready, pending/exact saved/mismatched/unverified replacement on return, stale and empty status, exit'
          : 'mobile: owner login gate, Settings navigation, direct reload, loopback host guidance, no horizontal overflow, exit');
      } finally {
        await context.close();
      }
    }
    await writeFile(`${out}/checks.txt`, `${checks.join('\n')}\nNo live provider, Phoenix server, or credentials used.\n`);
    console.log(checks.join('\n'));
  } finally {
    await browser.close();
  }
} finally {
  await server.close();
}
