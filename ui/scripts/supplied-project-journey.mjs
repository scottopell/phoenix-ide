import assert from 'node:assert/strict';
import { readFileSync, writeFileSync, renameSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { chromium } from 'playwright';

const { PHOENIX_PROJECT_BASE_URL: baseURL, PHOENIX_PROJECT_PASSWORD: password, PHOENIX_PROJECT_GIT_ROOT: first, PHOENIX_PROJECT_GIT_ROOT_TWO: second, PHOENIX_PROJECT_SHARED_ROOT: shared } = process.env;
const waitForHarness = () => new Promise((resolve, reject) => { process.stdin.once('data', resolve); process.stdin.once('error', reject); });
const git = (root, ...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' });
const roots = second ? [first, second] : [first];
const before = roots.map(root => ({ status: git(root, 'status', '--porcelain', '--untracked-files=all'), head: git(root, 'rev-parse', 'HEAD'), worktrees: git(root, 'worktree', 'list', '--porcelain'), original: readFileSync(`${root}/original`, 'utf8'), untracked: readFileSync(`${root}/existing-untracked`, 'utf8') }));
const browser = await chromium.launch({ headless: true });
try {
  const context = await browser.newContext({ baseURL });
  assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
  const page = await context.newPage();
  page.setDefaultTimeout(120000);
  await page.goto('/new');
  const panel = page.getByRole('region', { name: 'Managed Projects' });
  await panel.getByText('Save a Project', { exact: true }).click();
  await panel.getByLabel('Name', { exact: true }).fill('Supplied checkout fixture');
  await panel.getByLabel('Git checkout 1', { exact: true }).fill(first);
  if (second) {
    await panel.getByLabel('Git checkout 2', { exact: true }).fill(second);
    await panel.getByLabel('Shared folder', { exact: true }).fill(shared);
  }
  const saved = page.waitForResponse(r => r.url().endsWith('/api/managed-projects') && r.request().method() === 'POST');
  await panel.getByRole('button', { name: 'Save Project', exact: true }).click();
  const response = await saved;
  assert.equal(response.status(), 201, await response.text());
  const project = await response.json();
  await page.waitForFunction(id => document.querySelector('section[aria-label="Managed Projects"] select')?.value === id, project.id);
  const choice = page.getByRole('radio', { name: /Use these checkouts/ });
  await choice.check();
  for (const root of roots) await page.getByText(root, { exact: true }).first().waitFor();
  await page.locator('textarea.new-conv-textarea:visible').fill('Analyze the managed Project journey.');
  const memberPath = `/api/managed-projects/${project.id}/members`;
  const accepted = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
  await page.locator('button.new-conv-send:visible').click();
  const launch = await accepted;
  assert.equal(launch.status(), 202, await launch.text());
  const payload = launch.request().postDataJSON();
  assert.equal(payload.creation.workspace, 'use_this_checkout');
  const body = await launch.json();
  await page.getByText("I've analyzed the situation and here's what I found.", { exact: false }).waitFor();
  const replay = await context.request.post(memberPath, { data: payload, headers: { origin: baseURL } });
  assert.equal(replay.status(), 202, await replay.text());
  assert.deepEqual(await replay.json(), body);
  roots.forEach((root, i) => assert.deepEqual({ status: git(root, 'status', '--porcelain', '--untracked-files=all'), head: git(root, 'rev-parse', 'HEAD'), worktrees: git(root, 'worktree', 'list', '--porcelain'), original: readFileSync(`${root}/original`, 'utf8'), untracked: readFileSync(`${root}/existing-untracked`, 'utf8') }, before[i]));
  if (second) { writeFileSync(`${shared}/live`, 'live shared content'); }
  console.log(JSON.stringify({ phase: 'supplied-first-response', requestId: body.request_id, productId: body.product_conversation_id, shape: roots.length }));
  await waitForHarness();
  await page.reload();
  await page.locator('#message-input').fill(second ? 'Read and edit in the named first and second checkouts.' : 'Read and create in the available checkout.');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await page.getByText('Managed follow-up complete; unsafe operations refused.', { exact: false }).first().waitFor();
  const target = second || first;
  assert.equal(readFileSync(`${target}/created`, 'utf8'), 'new managed content');
  assert.equal(readFileSync(`${target}/original`, 'utf8'), 'edited managed content');
  assert.equal(readFileSync(`${target}/existing-untracked`, 'utf8'), before[roots.length - 1].untracked);
  if (second) assert.equal(readFileSync(`${shared}/live`, 'utf8'), 'live shared content');
  for (let i = 0; i < roots.length; i++) {
    assert.equal(git(roots[i], 'rev-parse', 'HEAD'), before[i].head);
    assert.equal(git(roots[i], 'worktree', 'list', '--porcelain'), before[i].worktrees);
    assert.equal(readFileSync(`${roots[i]}/existing-untracked`, 'utf8'), before[i].untracked);
  }
  console.log(JSON.stringify({ phase: 'supplied-restarted-tools', shape: roots.length }));
  await context.close();
} finally { await browser.close(); }
