import assert from 'node:assert/strict';
import { chromium } from 'playwright';

const { PHOENIX_PROJECT_BASE_URL: baseURL, PHOENIX_PROJECT_PASSWORD: password,
  PHOENIX_PROJECT_GIT_ROOT: first, PHOENIX_PROJECT_GIT_ROOT_TWO: second,
  PHOENIX_PROJECT_SHARED_ROOT: shared } = process.env;
const browser = await chromium.launch({ headless: true });
try {
  const context = await browser.newContext({ baseURL, viewport: { width: 1440, height: 1000 } });
  const anonymous = await context.request.get('/api/managed-projects');
  assert.equal(anonymous.status(), 401);
  assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
  const page = await context.newPage();
  const recentResponses = [];
  const recentPosts = [];
  const chatErrors = [];
  const browserErrors = [];
  let latestSnapshot = null;
  page.on('pageerror', error => browserErrors.push(error.message.slice(0, 500)));
  page.on('requestfailed', request => {
    if (new URL(request.url()).pathname.startsWith('/api/conversation-reads/')) {
      recentResponses.push({ path: new URL(request.url()).pathname, failure: request.failure()?.errorText });
      if (recentResponses.length > 30) recentResponses.shift();
    }
  });
  page.on('response', async response => {
    const path = new URL(response.url()).pathname;
    if (response.request().method() === 'POST' && path.startsWith('/api/')) {
      if (path.endsWith('/chat') && response.status() === 409) {
        try {
          const body = await response.json();
          chatErrors.push({ code: body.code ?? body.error_type ?? null });
        } catch { chatErrors.push({ code: null }); }
      }
      recentPosts.push({ path, status: response.status() });
      if (recentPosts.length > 10) recentPosts.shift();
    }
    if (path.startsWith('/api/conversation-reads/') || path.startsWith('/api/product-conversation-reads/')) {
      recentResponses.push({ path, status: response.status() });
      if (recentResponses.length > 30) recentResponses.shift();
      if (path === '/api/product-conversation-reads/snapshot' && response.ok()) {
        response.json().then(snapshot => {
          latestSnapshot = { lifecycle: snapshot.ordinary_lifecycle, transcript: snapshot.latest_transcript_row_id, opening: snapshot.latest_opening };
        }).catch(() => {});
      }
    }
  });
  page.setDefaultTimeout(30000);
  await page.goto('/new');
  const panel = page.getByRole('region', { name: 'Managed Projects' });
  await panel.getByText('Save a Project', { exact: true }).click();
  await panel.getByLabel('Name', { exact: true }).fill('Managed journey');
  await panel.getByLabel('Git checkout 1', { exact: true }).fill(first);
  await panel.getByLabel('Git checkout 2', { exact: true }).fill(second);
  await panel.getByLabel('Shared folder', { exact: true }).fill(shared);
  const savedPromise = page.waitForResponse(response => response.url().endsWith('/api/managed-projects') && response.request().method() === 'POST');
  await panel.getByRole('button', { name: 'Save Project', exact: true }).click();
  const saved = await savedPromise;
  assert.equal(saved.status(), 201);
  const project = await saved.json();
  await page.waitForFunction(id => document.querySelector('section[aria-label="Managed Projects"] select')?.value === id, project.id);
  assert.equal(await panel.getByRole('combobox').inputValue(), project.id);
  await page.locator('textarea.new-conv-textarea:visible').fill('Analyze the managed Project journey.');
  const acceptedPromise = page.waitForResponse(response => new URL(response.url()).pathname === `/api/managed-projects/${project.id}/members` && response.request().method() === 'POST');
  await page.locator('button.new-conv-send:visible').click();
  const accepted = await acceptedPromise;
  assert.equal(accepted.status(), 202, await accepted.text());
  const body = await accepted.json();
  assert.ok(body.request_id && body.product_conversation_id);
  try {
    await page.getByText("I've analyzed the situation and here's what I found.", { exact: false }).waitFor({ timeout: 120000 });
  } catch (error) {
    console.error('managed journey first response diagnostics:', JSON.stringify({
      requestId: body.request_id, url: page.url(),
      body: (await page.locator('body').innerText()).slice(0, 4000), recentResponses,
    }));
    throw error;
  }
  try {
    await page.locator('#message-input').waitFor({ state: 'visible', timeout: 120000 });
  } catch (error) {
    console.error('managed journey composer diagnostics:', JSON.stringify({
      requestId: body.request_id, productId: body.product_conversation_id, url: page.url(),
      body: (await page.locator('body').innerText()).slice(0, 4000), recentResponses, latestSnapshot,
      composerOwnerCount: await page.getByTestId('product-conversation-composer').count(),
      inputCount: await page.locator('#message-input').count(), browserErrors: browserErrors.slice(-10),
    }));
    throw error;
  }
  await page.locator('#messages').getByText('Analyze the managed Project journey.', { exact: true }).waitFor({ timeout: 120000 });
  assert.equal(await page.locator('#messages').getByText('Analyze the managed Project journey.', { exact: true }).count(), 1);
  console.log(JSON.stringify({ phase: 'managed-first-response', requestId: body.request_id, productId: body.product_conversation_id }));
  await new Promise((resolve, reject) => { process.stdin.once('data', resolve); process.stdin.once('error', reject); });
  await page.reload();
  await page.getByText("I've analyzed the situation and here's what I found.", { exact: false }).waitFor({ timeout: 120000 });
  await page.locator('#messages').getByText('Analyze the managed Project journey.', { exact: true }).waitFor({ timeout: 120000 });
  assert.equal(await page.locator('#messages').getByText('Analyze the managed Project journey.', { exact: true }).count(), 1);
  await page.locator('#message-input').fill('Read and create in checkout two.');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  try {
    await page.getByText('Managed follow-up complete; unsafe operations refused.', { exact: false }).first().waitFor({ timeout: 120000 });
  } catch (error) {
    console.error('managed journey follow-up diagnostics:', JSON.stringify({
      recentResponses, recentPosts, chatErrors, latestSnapshot, browserErrors: browserErrors.slice(-10),
      inputCount: await page.locator('#message-input').count(),
      followupVisible: await page.getByText('Read and create in checkout two.', { exact: false }).count(),
    }));
    throw error;
  }
  console.log(JSON.stringify({ phase: 'managed-cold-followup', requestId: body.request_id }));
  await context.close();
} finally {
  await browser.close();
}
