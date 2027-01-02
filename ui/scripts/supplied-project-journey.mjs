import assert from 'node:assert/strict';
import { readFileSync, writeFileSync, renameSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { chromium } from 'playwright';
import { finderQualification, witnessFinder } from './project-finder-witness.mjs';
import { verifyProjectFiles, verifyRestartedProjectFiles } from './project-files-witness.mjs';

const { PHOENIX_PROJECT_BASE_URL: baseURL, PHOENIX_PROJECT_PASSWORD: password, PHOENIX_PROJECT_GIT_ROOT: first, PHOENIX_PROJECT_GIT_ROOT_TWO: second, PHOENIX_PROJECT_SHARED_ROOT: shared } = process.env;
const waitForHarness = () => new Promise((resolve, reject) => { process.stdin.once('data', resolve); process.stdin.once('error', reject); });
const git = (root, ...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' });
const roots = second ? [first, second] : [first];
if (second) writeFileSync(`${shared}/live`, 'previous shared content');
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
  const memberResponse = () => page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
  renameSync(first, `${first}.unavailable`);
  let payload;
  try {
    const rejected = memberResponse();
    await page.locator('button.new-conv-send:visible').click();
    const response = await rejected;
    assert.equal(response.status(), 400, await response.text());
    payload = response.request().postDataJSON();
    assert.equal(payload.creation.workspace, 'use_this_checkout');
    assert.deepEqual(payload.expected_roots.map(root => root[1]), second ? [first, second, shared] : [first]);
    const recovery = page.getByRole('status', { name: 'Project restoration recovery' });
    await recovery.getByText('Use these checkouts (shared, not isolated)', { exact: false }).waitFor();
    await recovery.getByText(`Saved roots: ${(second ? [first, second, shared] : [first]).join(' · ')}`, { exact: true }).waitFor();
    await page.reload();
    await recovery.getByText('Use these checkouts (shared, not isolated)', { exact: false }).waitFor();
    await recovery.getByText(`Saved roots: ${(second ? [first, second, shared] : [first]).join(' · ')}`, { exact: true }).waitFor();
    await page.getByRole('button', { name: 'Retry original request' }).waitFor();
  } finally { renameSync(`${first}.unavailable`, first); }
  let resolveLost;
  const lost = new Promise(resolve => { resolveLost = resolve; });
  await page.route(`**${memberPath}`, async route => {
    const response = await route.fetch();
    assert.equal(response.status(), 202, await response.text());
    assert.deepEqual(route.request().postDataJSON(), payload);
    const body = await response.json();
    await route.abort('failed');
    resolveLost(body);
  });
  await page.getByRole('button', { name: 'Retry original request' }).click();
  const body = await lost;
  await page.unroute(`**${memberPath}`);
  assert.equal(body.request_id, payload.creation.request_id);
  await page.reload();
  await page.getByText("I've analyzed the situation and here's what I found.", { exact: false }).waitFor();
  assert.equal(await page.locator('#messages').getByText('Analyze the managed Project journey.', { exact: true }).count(), 1);
  roots.forEach((root, i) => assert.deepEqual({ status: git(root, 'status', '--porcelain', '--untracked-files=all'), head: git(root, 'rev-parse', 'HEAD'), worktrees: git(root, 'worktree', 'list', '--porcelain'), original: readFileSync(`${root}/original`, 'utf8'), untracked: readFileSync(`${root}/existing-untracked`, 'utf8') }, before[i]));
  if (second) {
    writeFileSync(`${shared}/live`, 'live shared content');
  }
  await verifyProjectFiles(page, {
    checkouts: before.map((root, i) => ({ path: roots[i], name: 'original', text: root.original })),
    shared: second ? { name: 'live', text: 'live shared content' } : undefined,
    ordinaryPath: first,
  });
  console.log(JSON.stringify({ phase: 'supplied-first-response', requestId: body.request_id, productId: body.product_conversation_id, shape: roots.length }));
  const handoff = await waitForHarness();
  const restartedFiles = before.map(root => ({ name: 'original', text: root.original }));
  const restartedShared = 'live shared content written after restart';
  if (second) {
    writeFileSync(`${shared}/live`, restartedShared);
    restartedFiles.push({ name: 'live', text: restartedShared });
  }
  await verifyRestartedProjectFiles(page, restartedFiles);
  if (finderQualification) {
    const { workspaceCwd } = JSON.parse(handoff.toString());
    if (!second) assert.equal(workspaceCwd, first);
    await witnessFinder(page, body, second ? workspaceCwd : first, second ? 'supplied-composed' : 'supplied-standalone');
  }
  console.log(JSON.stringify({ phase: 'supplied-restarted-browser-files', shape: roots.length, liveShared: !!second }));
  await page.locator('#message-input').fill(second ? 'Read and edit in the named first and second checkouts.' : 'Read and create in the available checkout.');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await page.getByText('Managed follow-up complete; unsafe operations refused.', { exact: false }).first().waitFor();
  const target = second || first;
  assert.equal(readFileSync(`${target}/created`, 'utf8'), 'new managed content');
  assert.equal(readFileSync(`${target}/original`, 'utf8'), 'edited managed content');
  assert.equal(readFileSync(`${target}/existing-untracked`, 'utf8'), before[roots.length - 1].untracked);
  if (second) assert.equal(readFileSync(`${shared}/live`, 'utf8'), restartedShared);
  for (let i = 0; i < roots.length; i++) {
    assert.equal(git(roots[i], 'rev-parse', 'HEAD'), before[i].head);
    assert.equal(git(roots[i], 'worktree', 'list', '--porcelain'), before[i].worktrees);
    assert.equal(readFileSync(`${roots[i]}/existing-untracked`, 'utf8'), before[i].untracked);
  }
  console.log(JSON.stringify({ phase: 'supplied-restarted-tools', shape: roots.length }));
  await context.close();
} finally { await browser.close(); }
