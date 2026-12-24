import assert from 'node:assert/strict';
import { chromium } from 'playwright';

let browser;
let phase = 'launch';
try {
  browser = await chromium.launch({
    headless: true,
    executablePath: process.env.PHOENIX_CHROME_EXECUTABLE,
    timeout: 15000,
  });
  const baseURL = process.env.PHOENIX_MCP_FIXTURE_BASE;
  const fixtureOrigin = new URL(baseURL).origin;
  const fixturePath = (url, path) => url.origin === fixtureOrigin && url.pathname === path;
  const context = await browser.newContext({ baseURL });
  const headers = { origin: baseURL };
  phase = 'owner login';
  const login = await context.request.post('/api/auth/login', {
    headers,
    data: { password: process.env.PHOENIX_MCP_FIXTURE_PASSWORD },
  });
  assert.equal(login.status(), 200);
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  phase = 'MCP connections';
  await page.goto('/settings/mcp');
  await page.getByRole('heading', { name: 'MCP connections' }).waitFor();
  const signIn = page.getByRole('link', { name: /^Sign in to public-catalog/ });
  const readStatus = async response => {
    assert.equal(response.status(), 200);
    const servers = await response.json();
    assert.equal(servers.length, 1);
    return servers[0];
  };
  const loadStatus = async () => readStatus(await context.request.get('/api/mcp/status', { headers, timeout: 10000 }));
  const checkPending = async () => {
    await signIn.waitFor();
    const slot = await loadStatus();
    assert.equal(slot.state, 'unauthorized');
    assert.equal(slot.tool_count, 0);
    assert.ok(typeof slot.pending_oauth_url === 'string' && slot.pending_oauth_url.length > 0);
    return new URL(slot.pending_oauth_url);
  };
  const initialFlow = await checkPending();
  const invoke = async () => (await context.request.post('/api/test/mcp/invoke', {
    headers, timeout: 10000,
  })).status();
  phase = 'pre-auth invocation refused';
  assert.equal(await invoke(), 409);

  async function callback(title, diagnostic, link = signIn, reSignIn = false) {
    const [tab] = await Promise.all([context.waitForEvent('page', { timeout: 10000 }), link.click()]);
    if (reSignIn) phase = 're-sign-in callback navigation';
    await tab.waitForURL(url => fixturePath(url, '/api/mcp/oauth/callback'), { timeout: 10000 });
    if (reSignIn) {
      phase = 're-sign-in callback result';
      if (await tab.getByRole('heading', { name: 'Authorization failed', exact: true }).isVisible()) {
        phase = 're-sign-in callback rejected';
      } else if (await tab.getByRole('heading', { name: 'Authorization saved; connection not ready', exact: true }).isVisible()) {
        phase = 're-sign-in grant saved without ready connection';
      }
    }
    await tab.getByRole('heading', { name: title, exact: true }).waitFor({ timeout: 10000 });
    if (diagnostic) {
      await tab.getByText(diagnostic).waitFor();
    }
    const content = await tab.locator('body').innerText();
    assert.ok(!/fixture-private|fixture-code|client_secret is missing\./.test(content));
    await tab.close();
  }
  phase = 'wrong state';
  await callback('Authorization failed', /state mismatch/);
  await checkPending();
  phase = 'token endpoint rejection';
  await callback('Authorization failed', /HTTP 4xx.*token endpoint reported a missing client secret/);
  await checkPending();
  const checkAuthenticated = async (reSignIn = false) => {
    // The callback schedules reconnection. Observe a status response from the
    // management page's refresh or regular poll before asserting its rendering.
    await Promise.all([
      page.waitForResponse(async response => {
        if (!fixturePath(new URL(response.url()), '/api/mcp/status') || response.request().method() !== 'GET') return false;
        const slot = await readStatus(response);
        if (slot.state !== 'ready') return false;
        assert.deepEqual(slot.tools, ['fixture_read']);
        return true;
      }, { timeout: 10000 }),
      page.getByRole('button', { name: 'Refresh status' }).click(),
    ]);
    if (reSignIn) phase = 're-sign-in catalog rendering';
    await page.getByText('Connected · 1 tool', { exact: true }).waitFor();
    assert.deepEqual((await loadStatus()).tools, ['fixture_read']);
  };
  phase = 'valid OAuth callback';
  await callback('Authorization complete');
  phase = 'initial authenticated catalog';
  await checkAuthenticated();
  phase = 'authenticated invocation';
  assert.equal(await invoke(), 200);
  phase = 'failed call returns original rejection';
  assert.equal(await invoke(), 401);
  phase = 'next call uses refreshed grant';
  assert.equal(await invoke(), 200);
  phase = 'definitive refresh rejection';
  assert.equal(await invoke(), 401);
  phase = 'reload preserves pending sign-in';
  const [reload] = await Promise.all([
    page.waitForResponse(response => new URL(response.url()).pathname === '/api/mcp/reload'
      && response.request().method() === 'POST'),
    page.getByRole('button', { name: 'Reload configuration' }).click(),
  ]);
  assert.equal(reload.status(), 200);
  assert.deepEqual((await reload.json()).failed, []);
  const renewedFlow = await checkPending();
  phase = 'revoked grant no longer serves';
  assert.equal(await invoke(), 409);
  phase = 're-sign-in current rendered link';
  const renewedState = renewedFlow.searchParams.get('state');
  assert.ok(renewedState && renewedState !== initialFlow.searchParams.get('state'));
  const link = (await page.waitForFunction(expected => {
    const anchor = document.querySelector('a[aria-label="Sign in to public-catalog (opens in a new tab)"]');
    return anchor?.href === expected ? anchor : null;
  }, renewedFlow.href, { timeout: 10000 })).asElement();
  assert.ok(link);
  phase = 're-sign-in popup';
  await callback('Authorization complete', undefined, link, true);
  phase = 're-sign-in ready catalog';
  await checkAuthenticated(true);
  phase = 're-sign-in authenticated invocation';
  assert.equal(await invoke(), 200);
} catch {
  // Playwright errors can contain full OAuth URLs. Report only a fixed phase name.
  console.error(`MCP first-sign-in journey failed at ${phase}`);
  process.exitCode = 1;
} finally {
  try {
    await browser?.close();
  } catch {
    console.error('MCP first-sign-in journey failed at browser cleanup');
    process.exitCode = 1;
  }
}
