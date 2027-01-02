// Runs against the existing managed Project browser fixture's real server.
// This is intentionally separate from the other Project journey scripts.
import assert from 'node:assert/strict';
import { renameSync, existsSync, mkdirSync, symlinkSync, unlinkSync, rmSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { chromium } from 'playwright';

const { PHOENIX_PROJECT_BASE_URL: baseURL, PHOENIX_PROJECT_PASSWORD: password, PHOENIX_PROJECT_GIT_ROOT: source } = process.env;
assert.ok(baseURL && password && source, 'fixture base URL, password and checkout are required');
const second = `${source}-second`;
const shared = `${source}-shared`;
execFileSync('git', ['clone', '--quiet', source, second]);
mkdirSync(shared);
const browser = await chromium.launch({ headless: true });
const origin = new URL(baseURL).origin;
const write = (context, path, data) => context.request.post(path, { headers: { Origin: origin }, data });

async function createRaceProject(context, name, checkout) {
  const response = await write(context, '/api/managed-projects', {
    name, checkout_one: checkout, checkout_two: null, shared_folder: null,
  });
  assert.equal(response.status(), 201, await response.text());
  return response.json();
}

async function pausedRaceSetup(context, name, workspace = 'managed_worktree') {
  const project = await createRaceProject(context, name, source);
  const page = await context.newPage();
  page.setDefaultTimeout(120000);
  await page.goto('/new');
  await page.getByRole('region', { name: 'Managed Projects' }).getByRole('combobox').selectOption(project.id);
  if (workspace === 'use_this_checkout') await page.getByRole('radio', { name: /use these checkouts/i }).check();
  await page.locator('textarea.new-conv-textarea:visible').fill(name);
  const memberPath = `/api/managed-projects/${project.id}/members`;
  const rejected = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
  renameSync(source, `${source}.unavailable`);
  try {
    await page.locator('button.new-conv-send:visible').click();
    const response = await rejected;
    assert.equal(response.status(), 400, await response.text());
    assert.equal((await response.json()).error_type, 'managed_root_unavailable');
    const original = response.request().postDataJSON();
    await page.getByRole('button', { name: 'Retry original request' }).waitFor();
    return { page, project, memberPath, original };
  } finally {
    renameSync(`${source}.unavailable`, source);
  }
}

async function selectSavedRecovery(page, requestId) {
  const available = page.getByRole('status', { name: 'Available Project recoveries' });
  const choice = available.getByRole('button', { name: new RegExp(`original ${requestId}`) });
  await choice.waitFor();
  await choice.click();
}

async function competingUiSelectionRace() {
  const context = await browser.newContext({ baseURL });
  try {
    assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
    const otherProject = await createRaceProject(context, 'Competing selection B', second);
    const { page, project, memberPath, original } = await pausedRaceSetup(context, 'Competing selection A');
    const settlePath = `${memberPath}/settle`;
    const settlement = page.waitForResponse(r => new URL(r.url()).pathname === settlePath && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Choose a Project instead' }).click();
    const settled = await settlement;
    assert.equal(settled.status(), 200, await settled.text());
    const decision = await settled.json();
    assert.equal(decision.kind, 'successor');
    assert.equal(decision.request_id, original.creation.request_id);
    await page.getByText('The original Project selection is not restored. Select a Project above before sending.').waitFor();
    await page.getByRole('button', { name: 'Submit saved request' }).waitFor({ state: 'visible' });
    await page.close();

    const tabs = await Promise.all([context.newPage(), context.newPage()]);
    for (const tab of tabs) tab.setDefaultTimeout(120000);
    await Promise.all(tabs.map(tab => tab.goto('/new')));
    const ordinaryDraft = 'Ordinary draft is independent of two recovery tabs';
    await tabs[0].locator('textarea.new-conv-textarea:visible').fill(ordinaryDraft);
    await tabs[0].waitForFunction(value => localStorage.getItem('phoenix-new-conversation-draft') === value, ordinaryDraft);
    await Promise.all(tabs.map(tab => selectSavedRecovery(tab, original.creation.request_id)));
    const savedSummary = tabs[0].getByRole('region', { name: 'Saved Project submission' });
    assert.match(await savedSummary.innerText(), new RegExp(original.creation.objective));
    assert.equal(await tabs[0].evaluate(() => localStorage.getItem('phoenix-new-conversation-draft')), ordinaryDraft);
    await tabs[0].getByRole('button', { name: 'Back to ordinary draft' }).click();
    await tabs[0].waitForFunction(value => [...document.querySelectorAll('textarea.new-conv-textarea')].some(input => input.getClientRects().length && input.value === value), ordinaryDraft);
    await selectSavedRecovery(tabs[0], original.creation.request_id);
    assert.match(await savedSummary.innerText(), new RegExp(original.creation.objective));
    await Promise.all(tabs.map((tab, index) => tab.getByRole('region', { name: 'Managed Projects' })
      .getByRole('combobox').selectOption(index === 0 ? project.id : otherProject.id)));
    assert.equal(await tabs[0].evaluate(() => localStorage.getItem('phoenix-new-conversation-draft')), ordinaryDraft);
    let release;
    let captured;
    const held = new Promise(resolve => { captured = resolve; });
    const gate = new Promise(resolve => { release = resolve; });
    const attempts = [];
    await context.route('**/api/managed-projects/*/members', async route => {
      if (route.request().method() !== 'POST') return route.continue();
      const attempt = { path: new URL(route.request().url()).pathname, body: route.request().postDataJSON() };
      attempts.push(attempt);
      captured(attempt);
      await gate;
      await route.continue();
    });
    await Promise.all(tabs.map(tab => tab.getByRole('button', { name: 'Submit saved request' }).click()));
    const winner = await held;
    assert.equal(winner.body.creation.request_id, decision.successor_request_id);
    const winnerIndex = winner.path === `/api/managed-projects/${project.id}/members` ? 0 : 1;
    assert.equal(winner.path, `/api/managed-projects/${winnerIndex === 0 ? project.id : otherProject.id}/members`);
    const loser = tabs[1 - winnerIndex];
    await loser.getByText(/different intent/i).and(loser.locator(':visible')).waitFor();
    assert.equal(attempts.length, 1, 'losing selection must not issue a member POST');
    assert.equal(await loser.evaluate(() => localStorage.getItem('phoenix-new-conversation-draft')), ordinaryDraft);
    const publication = tabs[winnerIndex].waitForResponse(async response => {
      if (response.request().method() !== 'GET' || !new URL(response.url()).pathname.startsWith('/api/product-conversations/creation/') || !response.ok()) return false;
      const body = await response.json();
      return body.kind === 'published' && body.request_id === decision.successor_request_id;
    }, { timeout: 120000 });
    const accepted = tabs[winnerIndex].waitForResponse(r => new URL(r.url()).pathname === winner.path && r.request().method() === 'POST');
    release();
    const response = await accepted;
    assert.equal(response.status(), 202, await response.text());
    const acceptedBody = await response.json();
    const published = await (await publication).json();
    assert.equal(published.product_conversation_id, acceptedBody.product_conversation_id);
    await tabs[winnerIndex].waitForURL(new URL(published.canonical_route, baseURL).href, { timeout: 120000 });
    assert.equal(attempts.length, 1);
    assert.equal(await loser.evaluate(() => localStorage.getItem('phoenix-new-conversation-draft')), ordinaryDraft);
    await loser.reload();
    await loser.waitForFunction(() => sessionStorage.getItem('phoenix-managed-recovery-draft') === null);
    await loser.waitForFunction(value => [...document.querySelectorAll('textarea.new-conv-textarea')].some(input => input.getClientRects().length && input.value === value), ordinaryDraft);
    assert.equal(await loser.getByText('The original Project selection is not restored. Select a Project above before sending.').count(), 0);
    await loser.locator('textarea.new-conv-textarea:visible').fill(`${ordinaryDraft} edited`);
    assert.equal(await loser.locator('textarea.new-conv-textarea:visible').inputValue(), `${ordinaryDraft} edited`);
    await loser.waitForFunction(() => [...document.querySelectorAll('button.new-conv-send')].some(button => button.getClientRects().length && !button.disabled));
    console.log(JSON.stringify({ phase: 'competing-ui-selection-race', competing_ui_selections: true, one_successor_post: true, unrelated_draft: true, publication: true, loser_reload_ordinary_draft: true }));
  } finally { await context.close(); }
}

async function delayedOriginalPostRace() {
  const context = await browser.newContext({ baseURL });
  try {
    assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
    const { page, memberPath, original } = await pausedRaceSetup(context, 'Delayed original POST');
    const other = await context.newPage();
    other.setDefaultTimeout(120000);
    await other.goto('/new');
    await selectSavedRecovery(other, original.creation.request_id);
    await other.getByRole('button', { name: 'Choose a Project instead' }).waitFor();
    let release;
    let captured;
    const held = new Promise(resolve => { captured = resolve; });
    const gate = new Promise(resolve => { release = resolve; });
    await page.route(`**${memberPath}`, async route => {
      if (route.request().method() !== 'POST') return route.continue();
      captured(route.request().postDataJSON());
      await gate;
      await route.continue();
    }, { times: 1 });
    const lateResponse = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Retry original request' }).click();
    assert.deepEqual(await held, original, 'held retry must be the original immutable request');
    const settlement = other.waitForResponse(r => new URL(r.url()).pathname === `${memberPath}/settle` && r.request().method() === 'POST');
    await other.getByRole('button', { name: 'Choose a Project instead' }).click();
    const response = await settlement;
    assert.equal(response.status(), 200, await response.text());
    const decision = await response.json();
    assert.equal(decision.kind, 'successor');
    assert.equal(decision.request_id, original.creation.request_id);
    assert.notEqual(decision.successor_request_id, decision.request_id);
    await other.getByText('The original Project selection is not restored. Select a Project above before sending.').waitFor();
    await other.getByRole('button', { name: 'Submit saved request' }).waitFor({ state: 'visible' });
    release();
    const late = await lateResponse;
    assert.equal(late.status(), 400, await late.text());
    assert.equal((await late.json()).error_type, 'managed_request_settled');
    const observation = await page.evaluate(async id => (await fetch(`/api/product-conversations/creation/${encodeURIComponent(id)}`)).status, original.creation.request_id);
    assert.equal(observation, 404, 'settled original must not create a product conversation');
    console.log(JSON.stringify({ phase: 'delayed-original-post-race', held_before_receipt: true, settlement_before_release: true, delayed_post_rejected: true, no_original_creation: true }));
  } finally { await context.close(); }
}

async function repeatedPauseJourney(workspace) {
  const context = await browser.newContext({ baseURL });
  try {
    assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
    const { page, project, memberPath, original } = await pausedRaceSetup(context, `Repeated pause ${workspace}`, workspace);
    const settlement = page.waitForResponse(r => new URL(r.url()).pathname === `${memberPath}/settle` && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Choose a Project instead' }).click();
    const decision = await (await settlement).json();
    assert.equal(decision.kind, 'successor');
    await page.getByText('The original Project selection is not restored. Select a Project above before sending.').waitFor();
    await page.getByRole('button', { name: 'Submit saved request' }).waitFor({ state: 'visible' });
    await page.getByRole('region', { name: 'Managed Projects' }).getByRole('combobox').selectOption(project.id);
    if (workspace === 'use_this_checkout') await page.getByRole('radio', { name: /use these checkouts/i }).check();
    let posts = 0;
    page.on('request', r => { if (new URL(r.url()).pathname === memberPath && r.method() === 'POST') posts++; });
    const responsePromise = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
    renameSync(source, `${source}.unavailable`);
    try {
      await page.getByRole('button', { name: 'Submit saved request' }).click();
      const response = await responsePromise;
      assert.equal(response.status(), 400, await response.text());
      assert.equal((await response.json()).error_type, 'managed_root_unavailable');
      assert.equal(response.request().postDataJSON().creation.request_id, decision.successor_request_id);
      await page.getByRole('button', { name: 'Retry original request' }).waitFor();
      await page.reload();
      await page.getByRole('button', { name: 'Retry original request' }).waitFor();
      assert.equal(posts, 1, 'reload must not resend a paused successor');
      const fresh = await context.newPage();
      await fresh.goto('/new');
      const ordinary = 'Unrelated draft during repeated pause';
      await fresh.locator('textarea.new-conv-textarea:visible').fill(ordinary);
      await fresh.waitForFunction(value => localStorage.getItem('phoenix-new-conversation-draft') === value, ordinary);
      const choices = fresh.getByRole('status', { name: 'Available Project recoveries' }).getByRole('button');
      await choices.first().waitFor();
      assert.equal(await choices.count(), 1, 'only the latest paused successor is discoverable');
      assert.match(await choices.first().innerText(), new RegExp(decision.successor_request_id));
      assert.doesNotMatch(await choices.first().innerText(), new RegExp(original.creation.request_id));
      await choices.first().click();
      assert.equal(await fresh.evaluate(() => localStorage.getItem('phoenix-new-conversation-draft')), ordinary);
      assert.equal(posts, 1);
      await fresh.close();
    } finally { if (existsSync(`${source}.unavailable`)) renameSync(`${source}.unavailable`, source); }
    console.log(JSON.stringify({ phase: 'repeated-pause-reload', workspace, latest_only: true, ordinary_draft: true, no_auto_resend: true }));
  } finally { await context.close(); }
}

async function changedRecipeJourney(workspace, mutation) {
  const context = await browser.newContext({ baseURL });
  try {
    assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
    const { page, project, memberPath, original } = await pausedRaceSetup(context, `${mutation} recipe ${workspace}`, workspace);
    const expected = { name: project.name, checkout_one: project.checkout_one, checkout_two: project.checkout_two, shared_folder: project.shared_folder };
    const changed = mutation === 'edited'
      ? await context.request.put(`/api/managed-projects/${project.id}`, { headers: { Origin: origin }, data: { expected, replacement: { ...expected, checkout_one: second } } })
      : await write(context, `/api/managed-projects/${project.id}/archive`, expected);
    assert.equal(changed.status(), mutation === 'edited' ? 200 : 204, await changed.text());
    const retry = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Retry original request' }).click();
    const rejected = await retry;
    assert.equal(rejected.status(), 400, await rejected.text());
    assert.equal((await rejected.json()).error_type, 'managed_recipe_changed');
    assert.deepEqual(rejected.request().postDataJSON(), original);
    await page.getByRole('button', { name: 'Choose a Project instead' }).waitFor();
    const settled = page.waitForResponse(r => new URL(r.url()).pathname === `${memberPath}/settle` && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Choose a Project instead' }).click();
    const decision = await (await settled).json();
    assert.equal(decision.kind, 'successor');
    await page.getByText('The original Project selection is not restored. Select a Project above before sending.').waitFor();
    await page.getByRole('button', { name: 'Submit saved request' }).waitFor({ state: 'visible' });
    assert.match(await page.getByRole('region', { name: 'Saved Project submission' }).innerText(), new RegExp(original.creation.objective));
    console.log(JSON.stringify({ phase: 'changed-recipe', workspace, mutation, exact_retry: true, explicit_reselection: true, objective_preserved: true }));
  } finally { await context.close(); }
}

async function ambiguousSelectionJourney(workspace) {
  const context = await browser.newContext({ baseURL });
  try {
    assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
    const { page, project, memberPath, original } = await pausedRaceSetup(context, `Ambiguous selection ${workspace}`, workspace);
    const duplicate = await createRaceProject(context, `Same checkout alternative ${workspace}`, source);
    let posts = 0;
    page.on('request', r => { if (r.method() === 'POST' && /\/api\/managed-projects\/[^/]+\/members$/.test(new URL(r.url()).pathname)) posts++; });
    const settlement = page.waitForResponse(r => new URL(r.url()).pathname === `${memberPath}/settle` && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Choose a Project instead' }).click();
    const response = await settlement;
    assert.equal(response.status(), 200, await response.text());
    assert.equal((await response.json()).kind, 'successor');
    await page.reload();
    await page.getByText('The original Project selection is not restored. Select a Project above before sending.').waitFor();
    await page.getByRole('button', { name: 'Submit saved request' }).waitFor({ state: 'visible' });
    const picker = page.getByRole('region', { name: 'Managed Projects' }).getByRole('combobox');
    assert.equal(await picker.inputValue(), '');
    assert.equal(await picker.locator(`option[value="${project.id}"]`).count(), 1);
    assert.equal(await picker.locator(`option[value="${duplicate.id}"]`).count(), 1);
    assert.equal(posts, 0, 'ambiguous Projects must not be automatically submitted');
    assert.match(await page.getByRole('region', { name: 'Saved Project submission' }).innerText(), new RegExp(original.creation.objective));
    await picker.selectOption(duplicate.id);
    assert.equal(await picker.inputValue(), duplicate.id);
    assert.equal(posts, 0, 'selection alone must not send');
    console.log(JSON.stringify({ phase: 'ambiguous-project-selection', workspace, no_auto_choice: true, no_auto_send: true, explicit_choice: true }));
  } finally { await context.close(); }
}

async function restoredSymlinkCollisionJourney(workspace) {
  const context = await browser.newContext({ baseURL });
  const alias = `${source}-shared-alias`;
  const validTarget = `${source}-valid-shared`;
  const collisionParent = `${source}-collision`;
  const collisionTarget = `${collisionParent}/${source.split('/').pop()}`;
  try {
    assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
    mkdirSync(collisionParent);
    mkdirSync(collisionTarget);
    mkdirSync(validTarget);
    symlinkSync(validTarget, alias);
    const freshProject = await createRaceProject(context, `Fresh collision selection ${workspace}`, second);
    const response = await write(context, '/api/managed-projects', { name: `Resolved name collision ${workspace}`, checkout_one: source, checkout_two: second, shared_folder: alias });
    assert.equal(response.status(), 201, await response.text());
    const project = await response.json();
    const page = await context.newPage();
    page.setDefaultTimeout(120000);
    await page.goto('/new');
    await page.getByRole('region', { name: 'Managed Projects' }).getByRole('combobox').selectOption(project.id);
    if (workspace === 'use_this_checkout') await page.getByRole('radio', { name: /use these checkouts/i }).check();
    const objective = `Preserve collision objective ${workspace}`;
    await page.locator('textarea.new-conv-textarea:visible').fill(objective);
    const memberPath = `/api/managed-projects/${project.id}/members`;
    unlinkSync(alias);
    const firstResponse = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
    await page.locator('button.new-conv-send:visible').click();
    const missing = await firstResponse;
    assert.equal(missing.status(), 400, await missing.text());
    assert.equal((await missing.json()).error_type, 'managed_root_unavailable');
    const original = missing.request().postDataJSON();
    await page.getByRole('button', { name: 'Retry original request' }).waitFor();
    symlinkSync(collisionTarget, alias);
    const retryResponse = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Retry original request' }).click();
    const rejected = await retryResponse;
    assert.equal(rejected.status(), 400, await rejected.text());
    assert.match(await rejected.text(), /same final folder name after following links/i);
    assert.deepEqual(rejected.request().postDataJSON(), original);
    await page.getByRole('button', { name: 'Choose a Project instead' }).waitFor();
    const lookup = await page.evaluate(async id => (await fetch(`/api/product-conversations/creation/${encodeURIComponent(id)}`)).status, original.creation.request_id);
    assert.equal(lookup, 404, 'ambiguous retry must not create a job');
    const settle = page.waitForResponse(r => new URL(r.url()).pathname === `${memberPath}/settle` && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Choose a Project instead' }).click();
    const settled = await settle;
    assert.equal(settled.status(), 200, await settled.text());
    const decision = await settled.json();
    assert.equal(decision.kind, 'successor');
    assert.equal(decision.request_id, original.creation.request_id);
    await page.getByText('The original Project selection is not restored. Select a Project above before sending.').waitFor();
    await page.getByRole('button', { name: 'Submit saved request' }).waitFor({ state: 'visible' });
    assert.match(await page.getByRole('region', { name: 'Saved Project submission' }).innerText(), new RegExp(objective));
    const picker = page.getByRole('region', { name: 'Managed Projects' }).getByRole('combobox');
    await picker.selectOption(freshProject.id);
    assert.equal(await picker.inputValue(), freshProject.id);
    assert.match(await page.getByRole('region', { name: 'Saved Project submission' }).innerText(), new RegExp(objective));
    assert.equal(await page.getByRole('button', { name: 'Submit saved request' }).isEnabled(), true);
    const late = await write(context, memberPath, original);
    assert.equal(late.status(), 400, await late.text());
    assert.equal((await late.json()).error_type, 'managed_request_settled');
    if (workspace === 'use_this_checkout') await page.getByRole('radio', { name: /use these checkouts/i }).check();
    const freshPath = `/api/managed-projects/${freshProject.id}/members`;
    const publishedPromise = page.waitForResponse(async response => {
      if (response.request().method() !== 'GET' || !new URL(response.url()).pathname.startsWith('/api/product-conversations/creation/') || !response.ok()) return false;
      const body = await response.json();
      return body.kind === 'published' && body.request_id === decision.successor_request_id;
    }, { timeout: 120000 });
    const acceptedPromise = page.waitForResponse(r => new URL(r.url()).pathname === freshPath && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Submit saved request' }).click();
    const accepted = await acceptedPromise;
    assert.equal(accepted.status(), 202, await accepted.text());
    const next = accepted.request().postDataJSON();
    assert.equal(next.creation.request_id, decision.successor_request_id);
    assert.equal(next.creation.objective, objective);
    assert.equal(next.creation.workspace ?? 'managed_worktree', workspace);
    const acceptedBody = await accepted.json();
    const published = await (await publishedPromise).json();
    assert.equal(published.product_conversation_id, acceptedBody.product_conversation_id);
    await page.waitForURL(new URL(published.canonical_route, baseURL).href, { timeout: 120000 });
    console.log(JSON.stringify({ phase: 'restored-symlink-collision', workspace, exact_retry: true, no_job: true, explicit_reselection: true, objective_preserved: true, late_original_fenced: true, successor_published: true }));
  } finally {
    if (existsSync(alias)) unlinkSync(alias);
    rmSync(collisionParent, { recursive: true, force: true });
    rmSync(validTarget, { recursive: true, force: true });
    await context.close();
  }
}

async function retryWinnerJourney(workspace) {
  const context = await browser.newContext({ baseURL });
  const missing = workspace === 'managed_worktree' ? shared : source;
  try {
    assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
    const page = await context.newPage();
    page.setDefaultTimeout(120000);
    await page.goto('/new');
    const panel = page.getByRole('region', { name: 'Managed Projects' });
    await panel.getByText('Save a Project', { exact: true }).click();
    await panel.getByLabel('Name', { exact: true }).fill(`Retry winner ${workspace}`);
    await panel.getByLabel('Git checkout 1', { exact: true }).fill(source);
    await panel.getByLabel('Git checkout 2', { exact: true }).fill(second);
    await panel.getByLabel('Shared folder', { exact: true }).fill(shared);
    const saving = page.waitForResponse(r => new URL(r.url()).pathname === '/api/managed-projects' && r.request().method() === 'POST');
    await panel.getByRole('button', { name: 'Save Project', exact: true }).click();
    const saved = await saving;
    assert.equal(saved.status(), 201, await saved.text());
    const project = await saved.json();
    await page.waitForFunction(id => document.querySelector('section[aria-label="Managed Projects"] select')?.value === id, project.id);
    if (workspace === 'use_this_checkout') await page.getByRole('radio', { name: /use these checkouts/i }).check();
    await page.locator('textarea.new-conv-textarea:visible').fill(`Retry winner ${workspace}`);
    const memberPath = `/api/managed-projects/${project.id}/members`;
    const originalResponse = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
    renameSync(missing, `${missing}.unavailable`);
    await page.locator('button.new-conv-send:visible').click();
    const rejected = await originalResponse;
    assert.equal(rejected.status(), 400, await rejected.text());
    assert.equal((await rejected.json()).error_type, 'managed_root_unavailable');
    const original = rejected.request().postDataJSON();
    const recoveryTab = await context.newPage();
    recoveryTab.setDefaultTimeout(120000);
    await recoveryTab.goto('/new');
    const ordinary = 'Ordinary draft survives retry winner';
    await recoveryTab.locator('textarea.new-conv-textarea:visible').fill(ordinary);
    const choice = recoveryTab.getByRole('status', { name: 'Available Project recoveries' }).getByRole('button', { name: /Recover/ });
    await choice.waitFor();
    await choice.click();
    await recoveryTab.getByRole('button', { name: 'Retry original request' }).waitFor();
    assert.equal(await recoveryTab.evaluate(() => localStorage.getItem('phoenix-new-conversation-draft')), ordinary);
    const loser = await context.newPage();
    loser.setDefaultTimeout(120000);
    await loser.goto('/new');
    await selectSavedRecovery(loser, original.creation.request_id);
    await loser.getByRole('button', { name: 'Retry original request' }).waitFor();
    let releaseObservation;
    let observationStarted;
    const observed = new Promise(resolve => { observationStarted = resolve; });
    const observationGate = new Promise(resolve => { releaseObservation = resolve; });
    await loser.route('**/api/product-conversations/creation/**', async route => {
      observationStarted();
      await observationGate;
      await route.continue();
    }, { times: 1 });
    await loser.reload();
    await observed;
    await loser.getByRole('region', { name: 'Saved Project submission' }).waitFor();
    for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
      await loser.setViewportSize(viewport);
      assert.equal(await loser.locator('textarea.new-conv-textarea:visible').count(), 0);
      assert.equal(await loser.locator('button.new-conv-send:visible').count(), 0);
      assert.equal(await loser.locator('.new-conv-bottom-input').isVisible(), false);
    }
    await loser.setViewportSize({ width: 1280, height: 800 });
    renameSync(`${missing}.unavailable`, missing);
    const retried = recoveryTab.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
    const publication = recoveryTab.waitForResponse(async r => {
      if (r.request().method() !== 'GET' || !new URL(r.url()).pathname.startsWith('/api/product-conversations/creation/') || !r.ok()) return false;
      const body = await r.json();
      return body.kind === 'published' && body.request_id === original.creation.request_id;
    }, { timeout: 120000 });
    await recoveryTab.getByRole('button', { name: 'Retry original request' }).click();
    const accepted = await retried;
    assert.equal(accepted.status(), 202, await accepted.text());
    assert.deepEqual(accepted.request().postDataJSON(), original);
    const published = await (await publication).json();
    await recoveryTab.waitForURL(new URL(published.canonical_route, baseURL).href, { timeout: 120000 });
    await recoveryTab.goto('/new');
    assert.equal(await recoveryTab.locator('textarea.new-conv-textarea:visible').inputValue(), ordinary);
    assert.equal(await recoveryTab.evaluate(() => sessionStorage.getItem('phoenix-managed-recovery-draft')), null);
    assert.equal(await recoveryTab.getByText('The original Project selection is not restored. Select a Project above before sending.').count(), 0);
    releaseObservation();
    await loser.waitForURL(new URL(published.canonical_route, baseURL).href, { timeout: 120000 });
    await loser.goto('/new');
    assert.equal(await loser.locator('textarea.new-conv-textarea:visible').inputValue(), ordinary);
    console.log(JSON.stringify({ phase: 'paused-retry-winner', workspace, exact_retry: true, publication: true, ordinary_draft_after_winner: true, saved_submission_read_only: true, desktop_composer_unavailable: true, mobile_composer_unavailable: true }));
  } finally {
    if (existsSync(`${missing}.unavailable`)) renameSync(`${missing}.unavailable`, missing);
    await context.close();
  }
}

async function successorJourney(workspace) {
  const context = await browser.newContext({ baseURL });
  try {
    assert.equal((await context.request.post('/api/auth/login', { data: { password } })).status(), 200);
    const page = await context.newPage();
    page.setDefaultTimeout(120000);
    await page.goto('/new');
    const panel = page.getByRole('region', { name: 'Managed Projects' });
    await panel.getByText('Save a Project', { exact: true }).click();
    await panel.getByLabel('Name', { exact: true }).fill(`Settlement ${workspace}`);
    await panel.getByLabel('Git checkout 1', { exact: true }).fill(source);
    await panel.getByLabel('Git checkout 2', { exact: true }).fill(second);
    await panel.getByLabel('Shared folder', { exact: true }).fill(shared);
    const saving = page.waitForResponse(r => new URL(r.url()).pathname === '/api/managed-projects' && r.request().method() === 'POST');
    await panel.getByRole('button', { name: 'Save Project', exact: true }).click();
    const saved = await saving;
    assert.equal(saved.status(), 201, await saved.text());
    const project = await saved.json();
    await page.waitForFunction(id => document.querySelector('section[aria-label="Managed Projects"] select')?.value === id, project.id);
    if (workspace === 'use_this_checkout') await page.getByRole('radio', { name: /use these checkouts/i }).check();
    await page.locator('input[type=file]').setInputFiles({ name: 'evidence.png', mimeType: 'image/png', buffer: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64') });
    await page.getByAltText('Attachment 1').first().waitFor();
    await page.locator('textarea.new-conv-textarea:visible').fill(`Settlement proof ${workspace}`);
    const memberPath = `/api/managed-projects/${project.id}/members`;
    const settlePath = `${memberPath}/settle`;
    const posts = [];
    page.on('request', request => {
      if (new URL(request.url()).pathname === memberPath && request.method() === 'POST') posts.push(request.postDataJSON());
    });
    const rejectedPromise = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
    // Exercise both kinds of unavailable supplied roots across the two policies.
    const missing = workspace === 'managed_worktree' ? shared : source;
    renameSync(missing, `${missing}.unavailable`);
    let original;
    try {
      await page.locator('button.new-conv-send:visible').click();
      const rejected = await rejectedPromise;
      assert.equal(rejected.status(), 400, await rejected.text());
      assert.equal((await rejected.json()).error_type, 'managed_root_unavailable');
      original = rejected.request().postDataJSON();
      assert.equal(original.creation.workspace ?? 'managed_worktree', workspace);
      assert.equal(original.creation.images.length, 1);
      assert.deepEqual(original.expected_roots.map(root => root[1]), [source, second, shared]);
      await page.getByRole('status', { name: 'Project restoration recovery' })
        .getByText(missing, { exact: false }).first().waitFor();
      await page.getByRole('button', { name: 'Retry original request' }).waitFor();
      const discoveryTab = await context.newPage();
      await discoveryTab.goto('/new');
      const unrelated = discoveryTab.locator('textarea.new-conv-textarea:visible');
      await unrelated.fill('Unrelated draft remains ordinary');
      await discoveryTab.getByRole('status', { name: 'Available Project recoveries' }).getByRole('button', { name: /Recover/ }).waitFor();
      assert.equal(await unrelated.inputValue(), 'Unrelated draft remains ordinary');
      await discoveryTab.close();
      const retry = page.waitForResponse(r => new URL(r.url()).pathname === memberPath && r.request().method() === 'POST');
      await page.getByRole('button', { name: 'Retry original request' }).click();
      const retried = await retry;
      assert.equal(retried.status(), 400, await retried.text());
      assert.deepEqual(retried.request().postDataJSON(), original, 'retry must preserve the exact original request');
      await page.getByRole('button', { name: 'Retry original request' }).waitFor();
      await page.reload();
      await page.getByRole('button', { name: 'Choose a Project instead' }).waitFor();
      assert.equal(posts.length, 2, 'reload must not admit the paused request');
    } finally {
      if (existsSync(`${missing}.unavailable`)) renameSync(`${missing}.unavailable`, missing);
    }

    // Fail the next durable write, after the real server has settled the request.
    // The second click must replay that same server receipt and persist it safely.
    await page.evaluate(() => {
      const originalTransaction = IDBDatabase.prototype.transaction;
      IDBDatabase.prototype.transaction = function (...args) {
        const stores = Array.isArray(args[0]) ? args[0] : [args[0]];
        if (this.name === 'phoenix-product-creation' && stores.includes('requests') && args[1] === 'readwrite') {
          IDBDatabase.prototype.transaction = originalTransaction;
          window.__settlementFailureInjected = true;
          throw new DOMException('injected settlement storage failure', 'QuotaExceededError');
        }
        return originalTransaction.apply(this, args);
      };
    });
    const failedSettlement = page.waitForResponse(r => new URL(r.url()).pathname === settlePath && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Choose a Project instead' }).click();
    const firstSettlement = await failedSettlement;
    assert.equal(firstSettlement.status(), 200, await firstSettlement.text());
    const firstDecision = await firstSettlement.json();
    await page.getByText(/injected settlement storage failure/).and(page.locator(':visible')).waitFor();
    assert.equal(await page.evaluate(() => window.__settlementFailureInjected), true);
    assert.equal(posts.length, 2, 'failed storage must not send the original or a successor');
    const settling = page.waitForResponse(r => new URL(r.url()).pathname === settlePath && r.request().method() === 'POST');
    await page.getByRole('button', { name: 'Choose a Project instead' }).click();
    const settled = await settling;
    assert.equal(settled.status(), 200, await settled.text());
    const decision = await settled.json();
    assert.deepEqual(firstDecision, decision, 'settlement retry must replay the first decision');
    assert.equal(decision.kind, 'successor');
    assert.equal(decision.request_id, original.creation.request_id);
    assert.notEqual(decision.successor_request_id, original.creation.request_id);
    assert.match(decision.successor_request_id, /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i);
    await page.getByText('The original Project selection is not restored. Select a Project above before sending.').waitFor();
    await page.getByRole('button', { name: 'Submit saved request' }).waitFor({ state: 'visible' });
    assert.equal(posts.length, 2, 'settlement must not submit a replacement');

    const replay = await write(context, settlePath, original);
    assert.equal(replay.status(), 200, await replay.text());
    assert.deepEqual(await replay.json(), decision);

    // A distinct browser page races the exact replay against a different intent.
    // The persisted settlement is already authoritative, so replay wins and the
    // competing payload must not be able to claim a second successor.
    const otherTab = await context.newPage();
    await otherTab.goto('/new');
    const ordinaryDraft = 'Unrelated ordinary draft; do not bind it to the paused request.';
    const draftInput = otherTab.locator('textarea.new-conv-textarea:visible');
    await draftInput.fill(ordinaryDraft);
    assert.equal(await draftInput.inputValue(), ordinaryDraft);
    let otherTabMemberPosts = 0;
    otherTab.on('request', request => {
      if (new URL(request.url()).pathname === memberPath && request.method() === 'POST') otherTabMemberPosts += 1;
    });
    const different = structuredClone(original);
    different.creation.objective += ' changed in competing tab';
    const [tabReplay, tabConflict] = await Promise.all([
      otherTab.evaluate(async ({ path, body }) => {
        const response = await fetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
        return { status: response.status, body: await response.json() };
      }, { path: settlePath, body: original }),
      write(context, settlePath, different),
    ]);
    assert.equal(tabReplay.status, 200, JSON.stringify(tabReplay.body));
    assert.deepEqual(tabReplay.body, decision);
    assert.equal(tabConflict.status(), 409, 'another tab cannot claim a successor for another intent');
    assert.equal(otherTabMemberPosts, 0, 'the ordinary draft must not submit as the paused request');
    const differentRecipe = structuredClone(original);
    differentRecipe.expected_roots[2][1] = `${shared}-other`;
    assert.equal((await write(context, settlePath, differentRecipe)).status(), 409, 'another tab cannot claim a successor for another recipe');
    await otherTab.close();

    const late = await write(context, memberPath, original);
    assert.equal(late.status(), 400, await late.text());
    assert.equal((await late.json()).error_type, 'managed_request_settled');

    await page.reload();
    await page.getByText('The original Project selection is not restored. Select a Project above before sending.').waitFor();
    await page.getByRole('button', { name: 'Submit saved request' }).waitFor({ state: 'visible' });
    assert.equal(posts.length, 2, 'reload must not submit the successor');
    await page.getByRole('region', { name: 'Managed Projects' }).getByRole('combobox').selectOption(project.id);
    if (workspace === 'use_this_checkout') await page.getByRole('radio', { name: /use these checkouts/i }).check();
        assert.match(await page.getByRole('region', { name: 'Saved Project submission' }).innerText(), new RegExp(original.creation.objective));
    let resolveWinner;
    let rejectWinner;
    const winner = new Promise((resolve, reject) => { resolveWinner = resolve; rejectWinner = reject; });
    await page.route(`**${memberPath}`, async route => {
      if (route.request().method() !== 'POST') return route.continue();
      try {
        const response = await route.fetch();
        const body = await response.json();
        const next = route.request().postDataJSON();
        resolveWinner({ status: response.status(), body, next });
        await route.abort('failed');
      } catch (error) { rejectWinner(error); throw error; }
    }, { times: 1 });
    const publishedPromise = page.waitForResponse(async response => {
      if (response.request().method() !== 'GET' || !new URL(response.url()).pathname.startsWith('/api/product-conversations/creation/') || !response.ok()) return false;
      const body = await response.json();
      return body.kind === 'published' && body.request_id === decision.successor_request_id;
    }, { timeout: 120000 });
    await page.getByRole('button', { name: 'Submit saved request' }).click();
    const accepted = await winner;
    assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
    const next = accepted.next;
    assert.equal(next.creation.request_id, decision.successor_request_id);
    assert.equal(next.creation.objective, original.creation.objective, 'settlement preserves the saved objective');
    assert.equal(next.creation.workspace ?? 'managed_worktree', workspace);
    assert.deepEqual(next.creation.images, original.creation.images, 'fresh Project selection must retain attachments');
    assert.equal(posts.length, 3);

    // Accepted-first ordering: once the member request is accepted, settlement
    // must report that acceptance rather than minting another successor.
    const acceptedSettlement = await write(context, settlePath, next);
    assert.equal(acceptedSettlement.status(), 200, await acceptedSettlement.text());
    const acceptedDecision = await acceptedSettlement.json();
    assert.equal(acceptedDecision.kind, 'accepted');
    assert.equal(acceptedDecision.request_id, next.creation.request_id);
    assert.ok(acceptedDecision.product_conversation_id);
    assert.equal(acceptedDecision.product_conversation_id, accepted.body.product_conversation_id);
    const published = await (await publishedPromise).json();
    assert.equal(published.product_conversation_id, accepted.body.product_conversation_id);
    await page.waitForURL(new URL(published.canonical_route, baseURL).href, { timeout: 120000 });
    assert.equal(posts.length, 3, 'lost response must be followed by observation, not a resend');
    console.log(JSON.stringify({ phase: 'paused-settlement-successor', workspace, original: decision.request_id, successor: decision.successor_request_id, accepted_first: acceptedDecision.request_id, settlement_api_conflict: true, delayed_post_rejected: true, ordinary_draft: true, settlement_replay: true, lost_response_winner: true, publication: true, settlement_storage_failure: true }));
  } finally {
    for (const root of [source, shared]) {
      if (existsSync(`${root}.unavailable`)) renameSync(`${root}.unavailable`, root);
    }
    await context.close();
  }
}

try {
  for (const workspace of ['managed_worktree', 'use_this_checkout']) {
    await restoredSymlinkCollisionJourney(workspace);
    await repeatedPauseJourney(workspace);
    await changedRecipeJourney(workspace, 'edited');
    await changedRecipeJourney(workspace, 'archived');
    await ambiguousSelectionJourney(workspace);
  }
  await competingUiSelectionRace();
  await delayedOriginalPostRace();
  await retryWinnerJourney('managed_worktree');
  await successorJourney('managed_worktree');
  await retryWinnerJourney('use_this_checkout');
  await successorJourney('use_this_checkout');
} finally {
  await browser.close();
}
