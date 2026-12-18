import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { isAbsolute } from 'node:path';
import { chromium } from 'playwright';

const origin = new URL(process.env.PHOENIX_PROJECT_BASE_URL);
const { PHOENIX_PROJECT_GIT_ROOT: gitRoot, PHOENIX_PROJECT_SHARED_ROOT: sharedRoot,
  PHOENIX_PROJECT_REPLACEMENT_ROOT: replacementRoot, PHOENIX_PROJECT_PASSWORD: password } = process.env;
assert.ok(origin.protocol === 'http:' && origin.hostname === '127.0.0.1' && origin.port
  && !origin.username && !origin.password && origin.pathname === '/' && !origin.search && !origin.hash,
  'qualification requires a bare HTTP loopback origin with its disposable server port');
assert.ok([gitRoot, sharedRoot, replacementRoot].every(path => path && isAbsolute(path))
  && new Set([gitRoot, sharedRoot, replacementRoot]).size === 3,
  'distinct absolute fixture paths are required');
assert.ok(password, 'the disposable owner password is required');

const browser = await chromium.launch({ headless: true, timeout: 15000 });
try {
  const context = await browser.newContext({ baseURL: origin.origin, viewport: { width: 1440, height: 1000 } });
  const login = await context.request.post('/api/auth/login', { data: { password }, maxRedirects: 0, timeout: 5000 })
    .catch(() => { throw new Error('owned browser login transport failed'); });
  assert.equal(login.status(), 200, 'ordinary owner login succeeded');
  const status = await context.request.get('/api/auth/status', { maxRedirects: 0, timeout: 5000 });
  assert.equal(status.status(), 200, 'owner status reachable');
  const auth = await status.json();
  assert.ok(auth.auth_required === true && auth.authenticated === true, 'authenticated owner session is required');

  const newPage = async () => {
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    return page;
  };
  const panelOf = tab => tab.getByRole('region', { name: 'Project blueprint', exact: true });
  const ordinary = await newPage();
  const qualificationRequests = [];
  ordinary.on('request', request => {
    const { origin: requestOrigin, pathname } = new URL(request.url());
    if (requestOrigin === origin.origin && pathname.startsWith('/api/test/projects/')) {
      qualificationRequests.push(pathname);
    }
  });
  await ordinary.goto('/new');
  await ordinary.locator('textarea.new-conv-textarea:visible').waitFor();
  assert.equal(await panelOf(ordinary).count(), 0, 'ordinary /new has no qualification panel');
  await ordinary.close();
  assert.deepEqual(qualificationRequests, [], 'ordinary /new made no Project qualification requests');

  const page = await newPage();
  await page.goto('/new?qualify-project-blueprint=1');
  const panel = panelOf(page);
  const name = `Blueprint ${randomUUID()}`;
  const rejectedName = `Rejected blueprint ${randomUUID()}`;
  const roots = [{ kind: 'git_checkout', location: gitRoot }, { kind: 'directory', location: sharedRoot }];
  const endpoint = '/api/test/projects/blueprints';
  const matches = (response, method, path) => new URL(response.url()).origin === origin.origin
    && new URL(response.url()).pathname === path && response.request().method() === method;
  const save = () => Promise.all([
    page.waitForResponse(response => matches(response, 'POST', endpoint)),
    panel.getByRole('button', { name: 'Save Project blueprint', exact: true }).click(),
  ]).then(([response]) => response);
  const field = label => panel.getByRole('textbox', { name: label, exact: true });

  await field('Project name').fill(name);
  await field('Root 1 path').fill(gitRoot);
  await field('Root 2 path').fill(sharedRoot);
  const created = await save();
  assert.equal(created.status(), 201, 'real blueprint save accepted');
  const saved = await created.json();
  const projectId = saved.id;
  assert.ok(typeof projectId === 'string' && /^[0-9a-f-]{36}$/i.test(projectId), 'server-assigned Project UUID');
  assert.deepEqual(saved, { id: projectId, name, roots });
  await panel.getByRole('heading', { name, exact: true }).waitFor();
  const savedURL = new URL(page.url());
  assert.equal(savedURL.searchParams.get('qualify-project-blueprint'), '1', 'readback preserves the qualification hint');
  assert.equal(savedURL.searchParams.get('project-blueprint'), projectId, 'app opens the saved stable ID');

  const projectPath = `${endpoint}/${encodeURIComponent(projectId)}`;
  const expectedRootLabels = orderedRoots => orderedRoots.map(root =>
    `${root.kind === 'git_checkout' ? 'Git checkout' : 'Shared folder'}: ${root.location}`);
  async function assertSavedView(tab, orderedRoots) {
    const persisted = panelOf(tab).locator(`[data-project-id="${projectId}"]`);
    const savedRoots = persisted.getByRole('list', { name: 'Saved roots' });
    await savedRoots.waitFor();
    assert.equal(await persisted.getByRole('heading', { name, exact: true }).count(), 1);
    assert.deepEqual(await savedRoots.getByRole('listitem').allTextContents(), expectedRootLabels(orderedRoots));
    assert.equal(new URL(tab.url()).searchParams.get('project-blueprint'), projectId);
  }
  async function reopen(orderedRoots) {
    const tab = await newPage();
    const [read] = await Promise.all([
      tab.waitForResponse(response => matches(response, 'GET', projectPath)),
      tab.goto(savedURL.href),
    ]);
    assert.equal(read.status(), 200, 'fresh app load reads the persisted blueprint');
    assert.deepEqual(await read.json(), { id: projectId, name, roots: orderedRoots });
    await assertSavedView(tab, orderedRoots);
    return tab;
  }
  const reopened = await reopen(roots);
  await reopened.close();

  await panel.getByRole('button', { name: 'New Project blueprint', exact: true }).click();
  await field('Project name').fill(rejectedName);
  await panel.getByRole('combobox', { name: 'Root 1 type' }).selectOption('directory');
  await field('Root 1 path').fill(sharedRoot);
  await field('Root 2 path').fill(sharedRoot);
  const refused = await save();
  assert.equal(refused.status(), 422, 'valid individual roots rejected as an overlapping pair');
  const { error } = await refused.json();
  assert.match(error, /physical alias/i);
  assert.match(error, /configured/i);
  assert.match(error, /resolved/i);
  assert.ok(error.includes(sharedRoot), 'diagnostic identifies the configured folder');
  const alert = panel.getByRole('alert');
  await alert.waitFor();
  assert.equal(await alert.textContent(), error, 'app renders the actionable server diagnostic');
  assert.equal(await field('Project name').inputValue(), rejectedName, 'name preserved on rejection');
  assert.equal(await field('Root 1 path').inputValue(), sharedRoot);
  assert.equal(await field('Root 2 path').inputValue(), sharedRoot);
  assert.equal(new URL(page.url()).searchParams.has('project-blueprint'), false, 'rejection did not open a saved blueprint');
  const editor = await reopen(roots);
  const editorPanel = panelOf(editor);
  const editButton = editorPanel.getByRole('button', { name: 'Edit Project blueprint', exact: true });
  const rootPath = index => editorPanel.getByRole('textbox', { name: `Root ${index} path`, exact: true });
  const rootType = index => editorPanel.getByRole('combobox', { name: `Root ${index} type`, exact: true });
  const replace = () => Promise.all([
    editor.waitForResponse(response => matches(response, 'PUT', projectPath)),
    editorPanel.getByRole('button', { name: 'Save blueprint changes', exact: true }).click(),
  ]).then(([response]) => response);
  await editButton.click();
  assert.equal(await rootPath(1).inputValue(), gitRoot);
  assert.equal(await rootPath(2).inputValue(), sharedRoot);
  await rootPath(2).fill(replacementRoot);
  const changedRoots = [roots[0], { kind: 'directory', location: replacementRoot }];
  const updated = await replace();
  assert.equal(updated.status(), 200, 'the replacement saved under the same Project ID');
  assert.deepEqual(updated.request().postDataJSON(), { roots: changedRoots });
  assert.deepEqual(await updated.json(), { id: projectId, name, roots: changedRoots });
  await assertSavedView(editor, changedRoots);
  await (await reopen(changedRoots)).close();

  await editButton.click();
  await rootType(1).selectOption('directory');
  await rootPath(1).fill(replacementRoot);
  const refusedEdit = await replace();
  assert.equal(refusedEdit.status(), 422, 'overlapping replacement refused');
  assert.deepEqual(refusedEdit.request().postDataJSON(), { roots: [changedRoots[1], changedRoots[1]] });
  const { error: editError } = await refusedEdit.json();
  assert.match(editError, /physical alias/i);
  assert.match(editError, /configured/i);
  assert.match(editError, /resolved/i);
  assert.ok(editError.includes(replacementRoot), 'diagnostic identifies the conflicting path');
  const editAlert = editorPanel.getByRole('alert');
  await editAlert.waitFor();
  assert.equal(await editAlert.textContent(), editError);
  for (const index of [1, 2]) {
    assert.equal(await rootPath(index).inputValue(), replacementRoot, 'refusal preserves the draft path');
    assert.equal(await rootType(index).inputValue(), 'directory', 'refusal preserves the draft type');
  }
  assert.equal(new URL(editor.url()).searchParams.get('project-blueprint'), projectId);
  await (await reopen(changedRoots)).close();

  const missingId = randomUUID();
  const missingURL = new URL(savedURL);
  missingURL.searchParams.set('project-blueprint', missingId);
  const missing = await newPage();
  const [missingRead] = await Promise.all([
    missing.waitForResponse(response => matches(response, 'GET', `${endpoint}/${missingId}`)),
    missing.goto(missingURL.href),
  ]);
  assert.equal(missingRead.status(), 404, 'a missing Project ID is not readable');
  const { error: missingError } = await missingRead.json();
  assert.ok(typeof missingError === 'string' && missingError.trim());
  const missingPanel = panelOf(missing);
  const missingAlert = missingPanel.getByRole('alert');
  await missingAlert.waitFor();
  assert.equal(await missingAlert.textContent(), missingError);
  assert.equal(await missingPanel.getByRole('button', { name: 'Edit Project blueprint', exact: true }).count(), 0);
  const listURL = '/new?qualify-project-blueprint=1';
  const retainedName = `Retained blueprint ${randomUUID()}`;
  // The rejected-create form in the original tab still has the directory/directory draft.
  await field('Project name').fill(retainedName);
  await panel.getByRole('combobox', { name: 'Root 1 type', exact: true }).selectOption('git_checkout');
  await field('Root 1 path').fill(gitRoot);
  const retained = await save();
  assert.equal(retained.status(), 201, 'positive control created through the UI');
  const retainedBlueprint = await retained.json();
  assert.equal(retainedBlueprint.name, retainedName);
  assert.ok(retainedBlueprint.id && retainedBlueprint.id !== projectId);
  await panel.getByRole('heading', { name: retainedName, exact: true }).waitFor();

  const discovery = await newPage();
  const discoveryPanel = panelOf(discovery);
  const activeList = discoveryPanel.getByRole('list', { name: 'Active Project blueprints', exact: true });
  const activeLink = (title) => activeList.getByRole('link', { name: title, exact: true });
  async function assertLoadedList(action, targetPresent) {
    const [listed] = await Promise.all([
      discovery.waitForResponse(response => matches(response, 'GET', endpoint)),
      action(),
    ]);
    assert.equal(listed.status(), 200, 'active list loaded from the server');
    const { projects } = await listed.json();
    assert.deepEqual(projects.find(project => project.id === retainedBlueprint.id), retainedBlueprint);
    assert.deepEqual(projects.find(project => project.id === projectId),
      targetPresent ? { id: projectId, name, roots: changedRoots } : undefined);
    const retainedLink = activeLink(retainedName);
    await retainedLink.waitFor();
    assert.equal(new URL(await retainedLink.getAttribute('href'), origin).searchParams.get('project-blueprint'), retainedBlueprint.id);
    assert.equal(await activeLink(name).count(), targetPresent ? 1 : 0);
    assert.equal(new URL(discovery.url()).searchParams.has('project-blueprint'), false);
  }
  await assertLoadedList(() => discovery.goto(listURL), true);
  assert.equal(new URL(await activeLink(name).getAttribute('href'), origin).searchParams.get('project-blueprint'), projectId);
  await activeLink(name).click();
  await assertSavedView(discovery, changedRoots);

  const archivePath = `${projectPath}/archive`;
  let archivePosts = 0;
  context.on('request', request => {
    const url = new URL(request.url());
    if (url.origin === origin.origin && url.pathname === archivePath && request.method() === 'POST') archivePosts++;
  });
  const archiveButton = discoveryPanel.getByRole('button', { name: 'Archive Project blueprint', exact: true });
  const dialog = discovery.getByTitle(`Archive ${name}?`, { exact: true });
  await archiveButton.click();
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  await dialog.waitFor({ state: 'detached' });
  assert.equal(archivePosts, 0, 'cancel made no archive POST');
  await assertLoadedList(() => discovery.goto(listURL), true);
  await activeLink(name).click();
  await assertSavedView(discovery, changedRoots);

  // Reopen the previously rejected editor's saved state, then hold an otherwise valid edit open.
  await editorPanel.getByRole('button', { name: 'Cancel edit', exact: true }).click();
  await editButton.click();
  await rootPath(2).fill(sharedRoot);
  await archiveButton.click();
  const confirm = dialog.getByRole('button', { name: 'Archive Project blueprint', exact: true });
  await assertLoadedList(async () => {
    const [archived] = await Promise.all([
      discovery.waitForResponse(response => matches(response, 'POST', archivePath)),
      confirm.click(),
    ]);
    assert.equal(archived.status(), 204, 'confirmed archive succeeded');
  }, false);
  assert.equal(archivePosts, 1, 'only the confirmed archive reached the server');

  const staleEdit = await replace();
  assert.equal(staleEdit.status(), 404, 'stale valid replacement cannot resurrect the archived Project');
  assert.deepEqual(staleEdit.request().postDataJSON(), { roots });
  const { error: staleError } = await staleEdit.json();
  assert.ok(typeof staleError === 'string' && staleError.trim());
  await editAlert.waitFor();
  assert.equal(await editAlert.textContent(), staleError);
  assert.equal(await rootPath(2).inputValue(), sharedRoot, 'stale edit keeps its draft');
  await assertLoadedList(() => discovery.reload(), false);

  const archivedView = await newPage();
  const [archivedRead] = await Promise.all([
    archivedView.waitForResponse(response => matches(response, 'GET', projectPath)),
    archivedView.goto(savedURL.href),
  ]);
  assert.equal(archivedRead.status(), 404, 'archived blueprint cannot reopen via an old ID');
  const { error: archivedError } = await archivedRead.json();
  assert.ok(typeof archivedError === 'string' && archivedError.trim());
  const archivedPanel = panelOf(archivedView);
  const archivedAlert = archivedPanel.getByRole('alert');
  await archivedAlert.waitFor();
  assert.equal(await archivedAlert.textContent(), archivedError);
  assert.equal(await archivedPanel.getByRole('button', { name: 'Edit Project blueprint', exact: true }).count(), 0);
  console.log(JSON.stringify({ projectId, rejectedName }));
} finally {
  await browser.close();
}
