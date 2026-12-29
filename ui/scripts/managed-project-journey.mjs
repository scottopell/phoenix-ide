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
  page.on('response', response => {
    if (response.url().includes('/api/product-conversations/')) {
      recentResponses.push({ url: response.url(), status: response.status() });
      if (recentResponses.length > 10) recentResponses.shift();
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
    await page.getByText("I've analyzed the situation and here's what I found.", { exact: false }).first().waitFor({ timeout: 120000 });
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
      body: (await page.locator('body').innerText()).slice(0, 4000), recentResponses,
    }));
    throw error;
  }
  console.log(JSON.stringify({ phase: 'managed-first-response', requestId: body.request_id, productId: body.product_conversation_id }));
  await new Promise((resolve, reject) => { process.stdin.once('data', resolve); process.stdin.once('error', reject); });
  await page.reload();
  await page.getByText("I've analyzed the situation and here's what I found.", { exact: false }).first().waitFor({ timeout: 120000 });
  await page.locator('#message-input').fill('Read and create in checkout two.');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await page.getByText('Managed follow-up complete; unsafe operations refused.', { exact: false }).first().waitFor({ timeout: 120000 });
  console.log(JSON.stringify({ phase: 'managed-cold-followup', requestId: body.request_id }));
  await context.close();
} finally {
  await browser.close();
}
