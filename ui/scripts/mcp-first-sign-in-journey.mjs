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
  const loadStatus = async () => {
    const response = await context.request.get('/api/mcp/status', { headers });
    assert.equal(response.status(), 200);
    const servers = await response.json();
    assert.equal(servers.length, 1);
    return servers[0];
  };
  const checkPending = async () => {
    await signIn.waitFor();
    const slot = await loadStatus();
    assert.equal(slot.state, 'unauthorized');
    assert.equal(slot.tool_count, 0);
  };
  await checkPending();
  const invoke = async () => (await context.request.post('/api/test/mcp/invoke', {
    headers, timeout: 10000,
  })).status();
  phase = 'pre-auth invocation refused';
  assert.equal(await invoke(), 409);

  async function callback(title, diagnostic) {
    const [tab] = await Promise.all([context.waitForEvent('page', { timeout: 10000 }), signIn.click()]);
    await tab.getByRole('heading', { name: title }).waitFor({ timeout: 10000 });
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
  const checkAuthenticated = async () => {
    await page.getByRole('button', { name: 'Refresh status' }).click();
    await page.getByText('Connected · 1 tool', { exact: true }).waitFor();
    assert.deepEqual((await loadStatus()).tools, ['fixture_read']);
  };
  phase = 'valid OAuth callback and catalog';
  await callback('Authorization complete');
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
  await checkPending();
  phase = 'revoked grant no longer serves';
  assert.equal(await invoke(), 409);
  phase = 're-sign-in after reload';
  await callback('Authorization complete');
  await checkAuthenticated();
  assert.equal(await invoke(), 200);
} catch {
  // Playwright errors can contain full OAuth URLs. Report only a fixed phase name.
  console.error(`MCP first-sign-in journey failed at ${phase}`);
  process.exitCode = 1;
} finally {
  await browser?.close();
}
