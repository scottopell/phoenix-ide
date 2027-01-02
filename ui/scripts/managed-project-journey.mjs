import assert from 'node:assert/strict';
import { readFileSync, writeFileSync, existsSync, readdirSync, renameSync, mkdirSync, rmdirSync, statSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { execFileSync } from 'node:child_process';
import { chromium } from 'playwright';
import { randomUUID } from 'node:crypto';
import { finderQualification, witnessFinder } from './project-finder-witness.mjs';
import { verifyProjectFiles } from './project-files-witness.mjs';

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
  let memberPostCount = 0;
  page.on('request', request => {
    if (request.method() === 'POST' && /^\/api\/managed-projects\/[^/]+\/members$/.test(new URL(request.url()).pathname)) memberPostCount++;
  });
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
  const memberResponse = () => page.waitForResponse(response => new URL(response.url()).pathname === `/api/managed-projects/${project.id}/members` && response.request().method() === 'POST');
  let originalRequest;
  for (const [index, root] of [first, second, shared].entries()) {
    renameSync(root, `${root}.unavailable`);
    try {
      const responsePromise = memberResponse();
      if (index === 0) await page.locator('button.new-conv-send:visible').click();
      else await page.getByRole('button', { name: 'Retry original request' }).click();
      const response = await responsePromise;
      assert.equal(response.status(), 400, await response.text());
      const payload = response.request().postDataJSON();
      if (!originalRequest) originalRequest = payload;
      assert.deepEqual(payload, originalRequest);
      assert.equal((await response.json()).error_type, 'managed_root_unavailable');
      await page.getByRole('status', { name: 'Project restoration recovery' }).getByText(['Git checkout 1', 'Git checkout 2', 'shared folder'][index], { exact: false }).first().waitFor();
      assert.equal((await context.request.get(`/api/product-conversations/creation/${payload.creation.request_id}`, { headers: { origin: baseURL } })).status(), 404);
      if (index === 0) {
        const countBeforeReload = memberPostCount;
        const observation = page.waitForResponse(response => new URL(response.url()).pathname === `/api/product-conversations/creation/${payload.creation.request_id}` && response.request().method() === 'GET');
        await page.reload();
        assert.equal((await observation).status(), 404);
        await page.getByRole('button', { name: 'Retry original request' }).waitFor();
        const nextObservation = await page.waitForResponse(response => new URL(response.url()).pathname === `/api/product-conversations/creation/${payload.creation.request_id}` && response.request().method() === 'GET');
        assert.equal(nextObservation.status(), 404);
        assert.equal(memberPostCount, countBeforeReload);
        await page.getByRole('region', { name: 'Saved Project submission' }).getByText('Original objective: Analyze the managed Project journey.', { exact: true }).waitFor();
        assert.equal(await page.locator('textarea.new-conv-textarea:visible, textarea.new-conv-textarea-mobile:visible').count(), 0);
      }
      console.log(JSON.stringify({ phase: 'managed-rejection', requestId: payload.creation.request_id, index }));
      await new Promise((resolve, reject) => { process.stdin.once('data', resolve); process.stdin.once('error', reject); });
    } finally { renameSync(`${root}.unavailable`, root); }
  }
  let resolveLost;
  const lostResponse = new Promise(resolve => { resolveLost = resolve; });
  const memberPath = `/api/managed-projects/${project.id}/members`;
  await page.route(`**${memberPath}`, async route => {
    const response = await route.fetch();
    assert.equal(response.status(), 202, await response.text());
    assert.deepEqual(route.request().postDataJSON(), originalRequest);
    const body = await response.json();
    console.log(JSON.stringify({ phase: 'managed-accepted-lost', requestId: body.request_id, productId: body.product_conversation_id, projectId: project.id }));
    await new Promise((resolve, reject) => { process.stdin.once('data', resolve); process.stdin.once('error', reject); });
    await route.abort('failed');
    resolveLost(body);
  });
  await page.getByRole('button', { name: 'Retry original request' }).click();
  const body = await lostResponse;
  await page.unroute(`**${memberPath}`);
  assert.equal(body.request_id, originalRequest.creation.request_id);
  assert.ok(body.request_id && body.product_conversation_id);
  const replay = await context.request.post(memberPath, { data: originalRequest, headers: { origin: baseURL } });
  assert.equal(replay.status(), 202, await replay.text());
  assert.deepEqual(await replay.json(), body);
  console.log(JSON.stringify({ phase: 'managed-replayed', requestId: body.request_id, productId: body.product_conversation_id, projectId: project.id }));
  await new Promise((resolve, reject) => { process.stdin.once('data', resolve); process.stdin.once('error', reject); });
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
  const handoff = await new Promise((resolve, reject) => { process.stdin.once('data', resolve); process.stdin.once('error', reject); });
  const { compositionCwd, managedFirst, managedSecond } = JSON.parse(handoff.toString());
  const status = cwd => execFileSync('git', ['status', '--porcelain', '--untracked-files=all'], { cwd, encoding: 'utf8' });
  for (const root of [first, second, managedFirst, managedSecond]) assert.equal(status(root), '');
  assert.equal(readFileSync(join(shared, 'sentinel'), 'utf8'), 'shared sentinel');
  assert.deepEqual(readdirSync(shared), ['sentinel']);
  writeFileSync(join(shared, 'sentinel'), 'live shared browser text');
  let filesEndpoint;
  try {
    filesEndpoint = await verifyProjectFiles(page, {
      checkouts: [
        { path: managedFirst, name: 'original', text: 'first sentinel' },
        { path: managedSecond, name: 'original', text: 'second sentinel' },
      ],
      shared: { name: 'sentinel', text: 'live shared browser text' },
      ordinaryPath: managedFirst,
    });
  } finally {
    writeFileSync(join(shared, 'sentinel'), 'shared sentinel');
  }
  await page.reload();
  await page.getByText("I've analyzed the situation and here's what I found.", { exact: false }).waitFor({ timeout: 120000 });
  await page.locator('#messages').getByText('Analyze the managed Project journey.', { exact: true }).waitFor({ timeout: 120000 });
  assert.equal(await page.locator('#messages').getByText('Analyze the managed Project journey.', { exact: true }).count(), 1);
  if (finderQualification) {
    await witnessFinder(page, body, compositionCwd, 'managed-composed');
  }
  await page.locator('#message-input').fill('Read and edit in the named first and second checkouts.');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  try {
    await page.getByText('Managed follow-up complete; unsafe operations refused.', { exact: false }).first().waitFor({ timeout: 120000 });
  } catch (error) {
    console.error('managed journey follow-up diagnostics:', JSON.stringify({
      recentResponses, recentPosts, chatErrors, latestSnapshot, browserErrors: browserErrors.slice(-10),
      inputCount: await page.locator('#message-input').count(),
      followupVisible: await page.getByText('Read and edit in the named first and second checkouts.', { exact: false }).count(),
    }));
    throw error;
  }
  assert.equal(readFileSync(join(managedSecond, 'created'), 'utf8'), 'new managed content');
  assert.equal(readFileSync(join(managedFirst, 'created'), 'utf8'), 'first new content');
  for (const [root, original] of [[first, 'first sentinel'], [second, 'second sentinel'], [managedFirst, 'edited first content'], [managedSecond, 'edited managed content']]) {
    assert.equal(readFileSync(join(root, 'original'), 'utf8'), original);
    assert.equal(status(root), root === managedSecond || root === managedFirst ? ' M original\n?? created\n' : '');
    if (root !== managedSecond && root !== managedFirst) assert.equal(existsSync(join(root, 'created')), false);
  }
  assert.equal(readFileSync(join(shared, 'sentinel'), 'utf8'), 'shared sentinel');
  assert.deepEqual(readdirSync(shared), ['sentinel']);
  const recovery = page.getByRole('link', { name: 'Managed edit recovery records and guidance' });
  await recovery.waitFor({ timeout: 120000 });
  await page.reload();
  await recovery.waitFor({ timeout: 120000 });
  const recoveryUrl = await recovery.getAttribute('href');
  assert.ok(recoveryUrl);
  const [popup] = await Promise.all([page.waitForEvent('popup'), recovery.click()]);
  await popup.waitForLoadState('domcontentloaded');
  const recoveryPage = JSON.parse(await popup.locator('body').innerText());
  await popup.close();
  assert.ok(recoveryPage.guidance.includes('unverified server-side candidates'));
  assert.ok(recoveryPage.records.some(record => record.outcome === 'exchanged' && record.workspace_device_inode && record.candidate_path_on_server.includes('.phoenix-edit-')));
  assert.deepEqual(new Set(recoveryPage.records.map(record => record.checkout_path_on_server)), new Set([managedFirst, managedSecond]));
  for (const checkout of [managedFirst, managedSecond]) {
    const record = recoveryPage.records.find(item => item.checkout_path_on_server === checkout);
    const metadata = statSync(checkout, { bigint: true });
    assert.equal(record.outcome, 'exchanged');
    assert.equal(record.checkout_device_inode, `${metadata.dev}:${metadata.ino}`);
  }
  const workspace = dirname(managedSecond);
  const movedWorkspace = `${workspace}-recovery-test-moved`;
  assert.equal(existsSync(movedWorkspace), false);
  renameSync(workspace, movedWorkspace);
  try {
    mkdirSync(workspace, { mode: 0o700 });
    await page.reload();
    const movedLink = page.getByRole('link', { name: 'Managed edit recovery records and guidance' });
    await movedLink.waitFor({ timeout: 120000 });
    const movedResponse = await context.request.get(await movedLink.getAttribute('href'), { headers: { origin: baseURL } });
    assert.equal(movedResponse.status(), 200);
    const movedPage = await movedResponse.json();
    assert.deepEqual(movedPage.records, recoveryPage.records);
    assert.ok(movedPage.guidance.includes('If moved or mismatched'));
  } finally {
    rmdirSync(workspace);
    renameSync(movedWorkspace, workspace);
  }
  const anonymousContext = await browser.newContext({ baseURL });
  assert.equal((await anonymousContext.request.get(recoveryUrl)).status(), 401);
  await anonymousContext.close();
  console.log(JSON.stringify({ phase: 'managed-cold-followup', requestId: body.request_id }));
  const memberUrl = page.url();
  await page.goto('/new');
  await panel.getByRole('combobox').selectOption(project.id);
  await panel.getByRole('button', { name: 'Edit Project' }).click();
  const form = panel.locator('form').filter({ has: page.getByRole('button', { name: 'Save changes' }) });
  await form.getByLabel('Git checkout 1', { exact: true }).fill(second);
  await form.getByLabel('Git checkout 2', { exact: true }).fill(first);
  const updated = page.waitForResponse(r => r.url().endsWith(`/api/managed-projects/${project.id}`) && r.request().method() === 'PUT');
  await form.getByRole('button', { name: 'Save changes' }).click();
  assert.equal((await updated).status(), 200);
  await page.locator('textarea.new-conv-textarea:visible').fill('Analyze the reordered Project journey.');
  const nextLaunch = memberResponse();
  const published = page.waitForResponse(async r => {
    if (r.request().method() !== 'GET' || !new URL(r.url()).pathname.startsWith('/api/product-conversations/creation/') || !r.ok()) return false;
    const result = await r.json();
    return result.kind === 'published' && result.request_id === nextRequestId;
  }, { timeout: 120000 });
  let nextRequestId;
  page.on('request', request => {
    if (new URL(request.url()).pathname === memberPath && request.method() === 'POST') nextRequestId = request.postDataJSON().creation.request_id;
  });
  await page.locator('button.new-conv-send:visible').click();
  const launched = await nextLaunch;
  assert.equal(launched.status(), 202, await launched.text());
  const nextPayload = launched.request().postDataJSON();
  const nextBody = await launched.json();
  assert.deepEqual(nextPayload.expected_roots, [['git_checkout', second], ['git_checkout', first], ['directory', shared]]);
  const publishedBody = await (await published).json();
  assert.equal(publishedBody.product_conversation_id, nextBody.product_conversation_id);
  await page.waitForURL(new URL(publishedBody.canonical_route, baseURL).href, { timeout: 120000 });
  await page.locator('#message-input').waitFor({ state: 'visible', timeout: 120000 });
  await page.locator('#messages').getByText('Analyze the reordered Project journey.', { exact: true }).waitFor({ timeout: 120000 });
  await page.locator('#messages').getByText('Reordered member ready.', { exact: true }).waitFor({ timeout: 120000 });
  await page.goto(memberUrl);
  await page.getByText('Managed follow-up complete; unsafe operations refused.', { exact: false }).first().waitFor();
  assert.equal(readFileSync(join(managedFirst, 'original'), 'utf8'), 'edited first content');
  assert.equal(readFileSync(join(managedSecond, 'original'), 'utf8'), 'edited managed content');
  await page.goto('/new');
  await panel.getByRole('combobox').selectOption(project.id);
  await panel.getByRole('button', { name: 'Archive Project' }).click();
  const archived = page.waitForResponse(r => r.url().endsWith(`/api/managed-projects/${project.id}/archive`) && r.request().method() === 'POST');
  await panel.getByRole('button', { name: 'Confirm archive' }).click();
  assert.equal((await archived).status(), 204);
  assert.equal((await context.request.get(filesEndpoint, { headers: { origin: baseURL } })).status(), 404);
  const replayArchived = await context.request.post(memberPath, { data: originalRequest, headers: { origin: baseURL } });
  assert.equal(replayArchived.status(), 202, await replayArchived.text());
  assert.deepEqual(await replayArchived.json(), body);
  nextPayload.creation.request_id = randomUUID();
  const refused = await context.request.post(memberPath, { data: nextPayload, headers: { origin: baseURL } });
  assert.equal(refused.status(), 400, await refused.text());
  assert.equal((await refused.json()).error_type, 'managed_recipe_changed');
  await page.goto(memberUrl);
  await page.getByText('Managed follow-up complete; unsafe operations refused.', { exact: false }).first().waitFor();
  await page.getByText('Managed journey · Archived', { exact: true }).waitFor();
  await page.getByRole('button', { name: /^History/ }).click();
  await page.locator(`[data-product-conversation-id="${process.env.PHOENIX_HISTORY_PRODUCT}"] .conv-item-main`).click();
  await page.getByText('Disposable History witness retained.', { exact: false }).first().waitFor();
  await page.goto(memberUrl);
  await page.getByText('Managed follow-up complete; unsafe operations refused.', { exact: false }).first().waitFor();
  console.log(JSON.stringify({ phase: 'managed-project-edited-archived', oldRequest: body.request_id, newRequest: nextBody.request_id, replayAccepted: true, archivedRefused: true, historyRetained: true, newMemberOpened: true }));
  await context.close();
} finally {
  await browser.close();
}
