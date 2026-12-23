import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { isAbsolute } from 'node:path';
import { isDeepStrictEqual } from 'node:util';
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

function awaitServerReady() {
  return new Promise((resolve, reject) => {
    const input = process.stdin;
    let line = '';
    const timer = setTimeout(() => finish(new Error('timed out waiting for ready')), 120000);
    function finish(error) {
      clearTimeout(timer);
      input.off('data', onData);
      input.off('end', onEnd);
      input.off('close', onEnd);
      input.off('error', finish);
      input.pause();
      if (error) reject(error);
      else resolve();
    }
    function onEnd() {
      finish(new Error('fixture stdin closed before ready'));
    }
    function onData(chunk) {
      line += chunk.toString('utf8');
      if (line.length > 1024) return finish(new Error('fixture ready line is too long'));
      const newline = line.indexOf('\n');
      if (newline === -1) return;
      try {
        assert.deepEqual(JSON.parse(line.slice(0, newline)), { phase: 'ready' });
        assert.equal(newline, line.length - 1);
      } catch {
        return finish(new Error('invalid fixture ready line'));
      }
      finish();
    }
    if (input.readableEnded || input.destroyed) return onEnd();
    input.on('data', onData);
    input.once('end', onEnd);
    input.once('close', onEnd);
    input.once('error', finish);
    input.resume();
  });
}

async function pauseForServerReopen(marker) {
  const ready = awaitServerReady();
  await Promise.all([
    ready,
    new Promise((resolve, reject) => {
      process.stdout.write(`${JSON.stringify(marker)}\n`, error => error ? reject(error) : resolve());
    }),
  ]);
}

const browser = await chromium.launch({ headless: true, timeout: 15000 });
try {
  const context = await browser.newContext({ baseURL: origin.origin, viewport: { width: 1440, height: 1000 } });
  async function loginOwner() {
    const login = await context.request.post('/api/auth/login', { data: { password }, maxRedirects: 0, timeout: 5000 })
      .catch(() => { throw new Error('owned browser login transport failed'); });
    assert.equal(login.status(), 200, 'ordinary owner login succeeded');
  }
  async function ownerAuthenticated() {
    const status = await context.request.get('/api/auth/status', { maxRedirects: 0, timeout: 5000 });
    assert.equal(status.status(), 200, 'owner status reachable');
    const auth = await status.json();
    assert.equal(auth.auth_required, true, 'fixture must require owner authentication');
    return auth.authenticated === true;
  }
  await loginOwner();
  assert.ok(await ownerAuthenticated(), 'authenticated owner session is required');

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

  const ordinaryCreationPosts = [];
  context.on('request', request => {
    const url = new URL(request.url());
    if (url.origin === origin.origin && request.method() === 'POST'
      && ['/api/product-conversations/new', '/api/conversations/new', '/api/conversations/new/with-attachments'].includes(url.pathname)) {
      ordinaryCreationPosts.push(url.pathname);
    }
  });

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
  await missing.close();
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
  assert.ok(isDeepStrictEqual(retainedBlueprint.roots, roots),
    'retained blueprint saves the supplied Git checkout and shared folder in order');
  await panel.getByRole('heading', { name: retainedName, exact: true }).waitFor();
  await page.close();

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

  const memberPath = `${projectPath}/members`;
  const memberCreationPosts = [];
  context.on('request', request => {
    const url = new URL(request.url());
    if (url.origin === origin.origin && url.pathname === memberPath && request.method() === 'POST') {
      memberCreationPosts.push(request.postDataJSON()?.requestId);
    }
  });
  const snapshotPath = '/api/product-conversation-reads/snapshot';
  const memberRegion = tab => panelOf(tab).getByRole('region', { name: 'Project member requests', exact: true });
  const workspaceRadio = (tab, name) => memberRegion(tab)
    .getByRole('radiogroup', { name: 'Workspace for this member', exact: true })
    .getByRole('radio', { name, exact: true });
  const requestMemberButton = tab => memberRegion(tab)
    .getByRole('button', { name: 'Request Project member', exact: true });
  const submitMember = (tab, path = memberPath) => Promise.all([
    tab.waitForResponse(response => matches(response, 'POST', path)),
    requestMemberButton(tab).click(),
  ]).then(([response]) => response);
  const accepted = await submitMember(discovery);
  assert.equal(accepted.status(), 202, 'mixed-root member request was durably accepted');
  const acceptedMember = await accepted.json();
  const { id: memberId, requestId } = acceptedMember;
  const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;
  assert.match(memberId, uuid, 'server reserved a product identity');
  assert.notEqual(memberId, projectId);
  assert.match(requestId, uuid, 'browser supplied a durable request identity');
  assert.deepEqual(accepted.request().postDataJSON(), { requestId }, 'the server captures roots from the saved Project');
  assert.deepEqual(acceptedMember, {
    id: memberId,
    requestId,
    status: 'pending',
    workspace: 'managed_worktree',
    roots: [
      { kind: 'managed_git', location: gitRoot },
      { kind: 'shared_folder', location: replacementRoot },
    ],
  });
  async function assertPendingMember(tab, publishedCount = 0) {
    const region = memberRegion(tab);
    const member = region.locator(`[data-member-id="${memberId}"]`);
    const status = member.getByRole('status');
    await status.waitFor();
    assert.equal(await status.textContent(), 'Pending — conversation not available yet');
    assert.deepEqual(await member.getByRole('list', { name: 'Captured workspace roots' }).getByRole('listitem').allTextContents(), [
      `Managed Git: ${gitRoot}`,
      `Shared folder: ${replacementRoot}`,
    ]);
    assert.equal(await member.getByRole('link').count(), 0, 'a pending member has no usable conversation link');
    assert.equal(await region.getByRole('link').count(), publishedCount);
    const url = new URL(tab.url());
    assert.equal(url.pathname, '/new', 'pending acceptance does not navigate to a conversation');
    assert.equal(url.searchParams.get('qualify-project-blueprint'), '1');
    assert.equal(url.searchParams.get('project-blueprint'), projectId);
  }
  await assertPendingMember(discovery);
  async function acceptExchange(tab, folder, path = memberPath, workspace = 'managed_worktree') {
    const direct = workspace === 'use_this_checkout';
    const response = await submitMember(tab, path);
    assert.equal(response.status(), 202, 'a separate mixed-root member was accepted for the exchange');
    const member = await response.json();
    assert.ok(typeof member.id === 'string' && uuid.test(member.id), 'acceptance provides a product identity');
    assert.ok(typeof member.requestId === 'string' && uuid.test(member.requestId), 'acceptance provides a request identity');
    assert.ok(![memberId, projectId].includes(member.id) && member.requestId !== requestId,
      'acceptance reserves distinct member and request identities');
    const expectedRequest = direct ? { requestId: member.requestId, workspace } : { requestId: member.requestId };
    assert.ok(isDeepStrictEqual(response.request().postDataJSON(), expectedRequest),
      'the member request sends the expected identity and choice without workspace paths');
    assert.ok(isDeepStrictEqual(member, {
      id: member.id,
      requestId: member.requestId,
      status: 'pending',
      workspace,
      roots: [
        { kind: direct ? 'direct_git' : 'managed_git', location: gitRoot },
        { kind: 'shared_folder', location: folder },
      ],
    }), 'acceptance captures the selected workspace and ordered Git and shared folder roots');
    const row = memberRegion(tab).locator(`[data-member-id="${member.id}"]`);
    await row.getByText('Pending — conversation not available yet', { exact: true }).waitFor();
    assert.equal(await row.getByRole('link').count(), 0);
    return member;
  }

  async function publishExchange(member, path = memberPath) {
    const response = await context.request.post(`${path}/${member.requestId}/publish`, {
      headers: { Authorization: `Bearer ${password}` }, maxRedirects: 0, timeout: 240000,
    });
    assert.equal(response.status(), 200, 'the isolated fixture published the accepted member');
    const { runtimeId, ...published } = await response.json();
    assert.ok(typeof published.slug === 'string' && published.slug.trim(), 'publication provides an ordinary conversation slug');
    assert.ok(typeof runtimeId === 'string' && uuid.test(runtimeId), 'publication provides the current runtime identity');
    assert.ok(isDeepStrictEqual(published, { ...member, status: 'published', slug: published.slug }),
      'publication preserves the member identity and captured roots');
    return { published, runtimeId };
  }

  const first = await publishExchange(await acceptExchange(discovery, replacementRoot));
  const firstExchange = await verifyActiveExchange(first, [first.published]);

  await editorPanel.getByRole('button', { name: 'Cancel edit', exact: true }).click();
  await editButton.click();
  await rootPath(2).fill(sharedRoot);
  const postAcceptEdit = await replace();
  assert.equal(postAcceptEdit.status(), 200, 'the blueprint can be edited after member acceptance');
  assert.deepEqual(postAcceptEdit.request().postDataJSON(), { roots });
  assert.deepEqual(await postAcceptEdit.json(), { id: projectId, name, roots });
  await assertSavedView(editor, roots);

  // Replay from the authenticated same-origin page without generating a new UUID.
  const replayed = await editor.evaluate(async ({ path, data }) => {
    const response = await fetch(path, {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(data),
      redirect: 'error', signal: AbortSignal.timeout(5000),
    });
    return { status: response.status, body: await response.json() };
  }, { path: memberPath, data: accepted.request().postDataJSON() });
  assert.equal(replayed.status, 202, 'identical request replays acceptance after a blueprint edit');
  assert.deepEqual(replayed.body, acceptedMember, 'replay keeps the reserved identity and original capture');

  let staleMemberView = await newPage();
  const [memberRead] = await Promise.all([
    staleMemberView.waitForResponse(response => matches(response, 'GET', memberPath)),
    staleMemberView.goto(savedURL.href),
  ]);
  assert.equal(memberRead.status(), 200, 'fresh Project page gets the pending request from the server');
  assertMembers(await memberRead.json(), [acceptedMember, first.published]);
  await assertSavedView(staleMemberView, roots);
  await assertPendingMember(staleMemberView, 1);

  const exchangeMember = await acceptExchange(staleMemberView, sharedRoot);
  const { id: exchangeMemberId, requestId: exchangeRequestId } = exchangeMember;
  assert.notEqual(exchangeMemberId, first.published.id);
  assert.notEqual(exchangeRequestId, first.published.requestId);
  await assertPendingMember(staleMemberView, 1);

  async function readInitialExchange(tab, deliveredRequestId, { exactlyTwoMessages = true, objective = '[[scenario:plain_text]] [[ttft:0]] Project member' } = {}) {
    const transcript = tab.getByTestId('product-conversation-transcript');
    const sent = transcript.locator('.message.user[data-sequence-id]').filter({
      has: tab.getByText(objective, { exact: true }),
    });
    await sent.waitFor();
    const userRowId = await sent.getAttribute('id');
    assert.ok(userRowId === `message-${deliveredRequestId}`, 'the visible input is the delivered creation objective');
    const assistant = transcript.locator('.assistant-message[data-sequence-id][data-message-id]').filter({
      has: tab.getByText(/^I've analyzed the situation and here's what I found\./),
    });
    await assistant.waitFor();
    const assistantMessageId = await assistant.getAttribute('data-message-id');
    assert.ok(assistantMessageId, 'the deterministic assistant reply has a persisted message identity');
    const userSequence = Number(await sent.getAttribute('data-sequence-id'));
    const assistantSequence = Number(await assistant.getAttribute('data-sequence-id'));
    assert.ok(userSequence > 0 && assistantSequence > userSequence, 'the persisted reply follows the creation objective');
    if (exactlyTwoMessages) {
      assert.equal(await transcript.locator('.message.user[data-sequence-id]').count(), 1,
        'the settled initial exchange contains only its delivered objective');
      assert.equal(await transcript.locator('.assistant-message[data-sequence-id][data-message-id]').count(), 1,
        'the settled initial exchange contains only its persisted reply');
    }
    return {
      messageId: userRowId.slice('message-'.length), assistantMessageId,
      userSequence, assistantSequence,
    };
  }

  async function readRuntimeState(tab, runtimeId) {
    const response = await tab.evaluate(async path => {
      const result = await fetch(path);
      return { status: result.status, body: await result.json() };
    }, `/api/test/projects/blueprints/runtime-state/${encodeURIComponent(runtimeId)}`);
    assert.equal(response.status, 200, 'authenticated fixture state is readable');
    return response.body;
  }

  async function openPublishedInitialExchange(tab, memberLink, { slug, id, requestId, runtimeId }) {
    const href = await memberLink.getAttribute('href');
    const [opening] = await Promise.all([
      tab.waitForResponse(response => matches(response, 'POST', snapshotPath)
        && response.request().postDataJSON()?.reference === slug),
      memberLink.click(),
    ]);
    assert.equal(opening.status(), 200, 'published link resolves via the ordinary conversation API');
    const snapshot = await opening.json();
    assert.ok(snapshot.product_conversation_id === id && snapshot.writable_transcript_row_id === runtimeId,
      'the published link resolves to the expected ordinary writable transcript');
    const initialExchange = await readInitialExchange(tab, requestId);
    await tab.close();

    const reopened = await newPage();
    const [fresh] = await Promise.all([
      reopened.waitForResponse(response => matches(response, 'POST', snapshotPath)),
      reopened.goto(snapshot.canonical_route),
    ]);
    assert.equal(fresh.status(), 200, 'ordinary conversation opens from a fresh tab');
    const freshSnapshot = await fresh.json();
    assert.ok(freshSnapshot.product_conversation_id === id && freshSnapshot.writable_transcript_row_id === runtimeId,
      'the fresh ordinary view resolves the same writable transcript');
    assert.ok(isDeepStrictEqual(await readInitialExchange(reopened, requestId), initialExchange),
      'the fresh ordinary view renders the same persisted initial exchange');
    assert.equal(await panelOf(reopened).count(), 0, 'ordinary conversation has no qualification panel');
    assert.equal(new URL(reopened.url()).searchParams.has('qualify-project-blueprint'), false);

    return { reopened, initialExchange, href, canonicalRoute: snapshot.canonical_route };
  }

  async function assertPublishedInitialExchange(tab, memberLink, member) {
    const { id, requestId, runtimeId } = member;
    const { reopened, initialExchange, href, canonicalRoute } = await openPublishedInitialExchange(tab, memberLink, member);
    const beforeDenial = await readRuntimeState(reopened, runtimeId);
    const persistedMessageIds = beforeDenial.messages.map(([id]) => id);
    const objectiveIndex = persistedMessageIds.indexOf(initialExchange.messageId);
    const replyIndex = persistedMessageIds.indexOf(initialExchange.assistantMessageId);
    assert.ok(objectiveIndex >= 0 && replyIndex > objectiveIndex,
      'fixture snapshot identifies the persisted objective followed by its reply');
    assert.deepEqual(beforeDenial.messages.filter(([, , type]) => type === 'user')
      .map(([id, sequence, , , , , origin]) => [id, sequence, origin]),
    [[initialExchange.messageId, initialExchange.userSequence, 'user_api']],
    'exactly one persisted user message is the creation objective');
    assert.deepEqual(beforeDenial.messages.filter(([, , type]) => type === 'agent')
      .map(([id, sequence]) => [id, sequence]),
    [[initialExchange.assistantMessageId, initialExchange.assistantSequence]],
    'exactly one persisted agent message is the displayed reply');
    for (const key of ['durableTurns', 'workflowEffects', 'steeringQueue', 'steeringReceipts', 'steeringExecutions']) {
      assert.ok(Array.isArray(beforeDenial[key]), `fixture snapshot contains ${key}`);
    }
    assert.equal(beforeDenial.activeRuntimeHandle, false, 'ordinary runtime manager has no Project handle');

    const followupId = randomUUID();
    const followup = await reopened.evaluate(async ({ path, payload }) => {
      const result = await fetch(path, {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload),
      });
      return { status: result.status, body: await result.json() };
    }, {
      path: `/api/conversations/${encodeURIComponent(runtimeId)}/chat`,
      payload: {
        text: `ordinary follow-up ${randomUUID()}`,
        message_id: followupId,
        expansion_policy: 'literal_text',
        images: [], files: [],
      },
    });
    assert.equal(followup.status, 409, 'ordinary runtime dispatch specifically refuses the Project workspace');
    const denial = followup.body;
    assert.match(denial.error, /Project workspace requires private admission/);
    const afterDenial = await readRuntimeState(reopened, runtimeId);
    assert.ok(isDeepStrictEqual(afterDenial, beforeDenial),
      'denied follow-up leaves observed messages, turn and effect identities, steering records, and runtime handle unchanged');
    const [afterDenialRead] = await Promise.all([
      reopened.waitForResponse(response => matches(response, 'POST', snapshotPath)),
      reopened.reload(),
    ]);
    assert.equal(afterDenialRead.status(), 200, 'the post-denial persisted snapshot remains readable');
    const afterDenialSnapshot = await afterDenialRead.json();
    assert.equal(afterDenialSnapshot.product_conversation_id, id);
    assert.equal(afterDenialSnapshot.writable_transcript_row_id, runtimeId);
    const afterDeniedFollowup = await readInitialExchange(reopened, requestId);
    assert.deepEqual(afterDeniedFollowup, initialExchange,
      'the ordinary view still renders the same persisted initial exchange');
    await reopened.close();
    return { ...initialExchange, href, canonicalRoute };
  }

  const creationPostsAtCut = [requestId, first.published.requestId, requestId, exchangeRequestId];
  assert.deepEqual(memberCreationPosts, creationPostsAtCut, 'B was submitted exactly once before restart');

  // Retire every old document and its streams before the harness joins the old server.
  await Promise.all([discovery.goto('about:blank'), editor.goto('about:blank'), staleMemberView.close()]);
  await pauseForServerReopen({ phase: 'b-accepted', requestId: exchangeRequestId });
  if (!await ownerAuthenticated()) await loginOwner();
  assert.ok(await ownerAuthenticated(), 'authenticated owner session is required after restart');

  staleMemberView = await newPage();
  const [recoveredMembers] = await Promise.all([
    staleMemberView.waitForResponse(response => matches(response, 'GET', memberPath)),
    staleMemberView.goto(savedURL.href),
  ]);
  assert.equal(recoveredMembers.status(), 200, 'fresh server reads the persisted members before resuming delivery');
  assertMembers(await recoveredMembers.json(), [acceptedMember, first.published, exchangeMember]);
  await assertSavedView(staleMemberView, roots);
  await assertPendingMember(staleMemberView, 1);
  const recoveredB = memberRegion(staleMemberView).locator(`[data-member-id="${exchangeMemberId}"]`);
  await recoveredB.getByText('Pending — conversation not available yet', { exact: true }).waitFor();
  assert.equal(await recoveredB.getByRole('link').count(), 0, 'B stays pending after restart until explicit publication');
  await publishedLink(memberRegion(staleMemberView), first.published);
  assert.deepEqual(memberCreationPosts, creationPostsAtCut, 'restart readback did not resubmit creation');

  const second = await publishExchange(exchangeMember);
  const beforePublishRetry = await readRuntimeState(staleMemberView, second.runtimeId);
  assert.deepEqual(await publishExchange(exchangeMember), second, 'retry returns the same B publication receipt');
  assert.ok(isDeepStrictEqual(await readRuntimeState(staleMemberView, second.runtimeId), beforePublishRetry),
    'publish retry leaves the observed persisted runtime state unchanged');
  assert.deepEqual(memberCreationPosts, creationPostsAtCut, 'B publication and retry did not resubmit creation');
  assert.notEqual(first.runtimeId, second.runtimeId);
  assert.notEqual(first.published.slug, second.published.slug);

  function assertMembers({ members }, expected) {
    assert.equal(members.length, expected.length);
    for (const item of expected) {
      assert.ok(isDeepStrictEqual(members.find(member => member.id === item.id), item),
        'member readback matches the expected receipt');
    }
  }

  async function publishedLink(region, member) {
    const capturedRootLabels = { managed_git: 'Managed Git', direct_git: 'Direct Git', shared_folder: 'Shared folder' };
    const row = region.locator(`[data-member-id="${member.id}"]`);
    const link = row.getByRole('link', { name: 'Open Project member conversation', exact: true });
    await link.waitFor();
    assert.ok(await link.getAttribute('href') === `/c/${encodeURIComponent(member.slug)}`,
      'the member links to its published conversation');
    assert.equal(await row.getByText('Pending — conversation not available yet', { exact: true }).count(), 0);
    assert.ok(isDeepStrictEqual(
      await row.getByRole('list', { name: 'Captured workspace roots' }).getByRole('listitem').allTextContents(),
      member.roots.map(root => `${capturedRootLabels[root.kind]}: ${root.location}`),
    ), 'published member renders its captured roots in order');
    return link;
  }

  async function verifyActiveExchange({ published, runtimeId }, publishedMembers) {
    const tab = await newPage();
    const [read] = await Promise.all([
      tab.waitForResponse(response => matches(response, 'GET', memberPath)),
      tab.goto(savedURL.href),
    ]);
    assert.equal(read.status(), 200, 'fresh Project page reads the published members from the server');
    assertMembers(await read.json(), [acceptedMember, ...publishedMembers]);
    await assertPendingMember(tab, publishedMembers.length);
    const region = memberRegion(tab);
    for (const member of publishedMembers) {
      if (member.id !== published.id) await publishedLink(region, member);
    }
    return assertPublishedInitialExchange(tab, await publishedLink(region, published), { ...published, runtimeId });
  }

  const secondExchange = await verifyActiveExchange(second, [first.published, second.published]);
  assert.notEqual(firstExchange.messageId, secondExchange.messageId);
  assert.notEqual(firstExchange.assistantMessageId, secondExchange.assistantMessageId);
  assert.notEqual(firstExchange.canonicalRoute, secondExchange.canonicalRoute);

  const editPath = '0-managed/keep';
  const siblingBeforeEdit = await readRuntimeState(staleMemberView, first.runtimeId);
  const targetBeforeEdit = await readRuntimeState(staleMemberView, second.runtimeId);
  const editResponse = await context.request.post(`${memberPath}/${exchangeRequestId}/edit`, {
    headers: { Authorization: `Bearer ${password}` }, maxRedirects: 0, timeout: 420000,
  });
  if (editResponse.status() !== 200) {
    const allowedErrors = [
      'member lookup',
      'initial selection and snapshot',
      'queue and mapping swap',
      'mapping refusal wake',
      'mapping refusal cleanup failure',
      'mapping refusal unexpected admission',
      'mapping refusal unexpected error',
      'mapping restoration and state verification',
      'edit selection and wake',
      'edit settlement or retirement',
      'persisted edit history verification',
      'edit history append count',
      'edit history user identity',
      'edit history tool invocation',
      'edit history tool result shape',
      'edit history tool result error',
      'edit history final agent',
      'unknown stage',
    ].map(stage => `qualification failed at ${stage}`);
    allowedErrors.push('edit task stopped');
    const response = await editResponse.json().catch(() => null);
    const safeError = allowedErrors.find(message => message === response?.error);
    assert.fail(`the isolated fixture did not complete B’s file-tool turn (HTTP ${editResponse.status()})${safeError ? `: ${safeError}` : ''}`);
  }
  const managedEdit = await editResponse.json();
  assert.ok(isDeepStrictEqual(await readRuntimeState(staleMemberView, first.runtimeId), siblingBeforeEdit),
    'B’s file-tool turn leaves A’s observed runtime state unchanged');
  const targetAfterEdit = await readRuntimeState(staleMemberView, second.runtimeId);
  const managedEditProof = assertPersistedEdit(targetBeforeEdit.messages, targetAfterEdit.messages, managedEdit, {
    runtimeId: second.runtimeId, path: editPath, changed: 'git-content-edited',
  });

  function parseEditMessage(content) {
    try {
      return JSON.parse(content);
    } catch {
      assert.fail('persisted edit message content must be valid JSON');
    }
  }

  function assertPersistedEdit(initialMessages, messages, receipt, { runtimeId, path, changed }) {
    assert.ok(receipt?.runtimeId === runtimeId, 'the edit receipt identifies the expected runtime');
    for (const id of [receipt.messageId, receipt.toolMessageId, receipt.assistantMessageId]) {
      assert.ok(typeof id === 'string' && id.trim(), 'the edit receipt contains every message identity');
    }
    assert.ok(typeof receipt.toolUseId === 'string' && /^[a-zA-Z0-9_-]+$/.test(receipt.toolUseId),
      'the edit receipt contains a valid tool use identity');
    assert.ok(isDeepStrictEqual(messages.slice(0, initialMessages.length), initialMessages),
      'The original objective and reply are an unchanged persisted prefix');
    const added = messages.slice(initialMessages.length);
    assert.ok(isDeepStrictEqual(added.map(([, , role]) => role), ['user', 'agent', 'tool', 'agent']),
      'The member appends only the file-tool turn, not another initial exchange');
    const [input, invocation, toolResult, reply] = added;
    assert.ok(isDeepStrictEqual([input[0], toolResult[0], reply[0]],
      [receipt.messageId, receipt.toolMessageId, receipt.assistantMessageId]),
      'The persisted edit message IDs match the receipt');
    const blocks = parseEditMessage(invocation[3]);
    assert.ok(Array.isArray(blocks), 'the persisted tool invocation contains agent content blocks');
    const uses = blocks.filter(block => block?.type === 'tool_use');
    assert.equal(uses.length, 1, 'one real tool call was persisted');
    assert.ok(uses[0].id === receipt.toolUseId, 'the persisted invocation matches the receipt tool use ID');
    assert.ok(uses[0].name === 'patch', 'the persisted invocation uses patch');
    assert.ok(uses[0].input?.path === path, 'the persisted invocation targets the fixture file');
    const result = parseEditMessage(toolResult[3]);
    assert.ok(result?.tool_use_id === receipt.toolUseId, 'the persisted result matches the receipt tool use ID');
    assert.ok(result.is_error === false, 'the persisted patch result is successful');
    assert.ok(typeof result.content === 'string' && result.content.includes(path) && result.content.includes(changed),
      'the persisted result identifies the fixture file and edited content');
    assert.ok(added.every(([, sequence], index) => sequence > (index ? added[index - 1][1] : initialMessages.at(-1)[1])),
      'the file-tool messages follow the initial exchange in persisted order');
    assert.equal(new Set(messages.map(([id]) => id)).size, messages.length);
    return { initialMessages, input, invocation, reply };
  }

  function initialExchangeRows(messages) {
    const rows = messages.filter(([, , role]) => role === 'user' || role === 'agent');
    assert.equal(rows.length, 2, 'the persisted initial exchange has exactly two chat rows');
    return rows;
  }

  async function assertVisibleMessageOrder(transcript, expected) {
    const rows = await transcript.locator('.message[id][data-sequence-id]').evaluateAll(elements => elements
      .filter(row => !row.parentElement?.closest('.message[id][data-sequence-id]') && row.getClientRects().length > 0)
      .map(row => [row.id, Number(row.getAttribute('data-sequence-id'))]));
    assert.ok(isDeepStrictEqual(rows, expected.map(([id, sequence]) => [`message-${id}`, sequence])),
      'the transcript renders exactly the expected message identities in persisted order');
  }

  function assertVisibleManagedEdit(tab) {
    return assertVisibleEdit(tab, managedEdit, managedEditProof, {
      path: editPath, changed: 'git-content-edited',
      prompt: 'Edit the managed Project fixture file.', replyText: 'Managed fixture edit complete.',
    });
  }

  async function assertVisibleEdit(tab, receipt, { initialMessages, input, invocation, reply }, { path, changed, prompt, replyText }) {
    const transcript = tab.getByTestId('product-conversation-transcript');
    const userRow = transcript.locator(`.message.user[id=${JSON.stringify(`message-${receipt.messageId}`)}]`);
    const finalRow = transcript.locator(`.assistant-message[data-message-id=${JSON.stringify(receipt.assistantMessageId)}]`);
    await userRow.getByText(prompt, { exact: true }).waitFor();
    await finalRow.getByText(replyText, { exact: true }).waitFor();
    assert.ok(Number(await userRow.getAttribute('data-sequence-id')) === input[1]
      && Number(await finalRow.getAttribute('data-sequence-id')) === reply[1],
      'the rendered edit prompt and final reply retain their persisted sequences');
    const toolSelector = `[data-tool-id="${receipt.toolUseId}"]`;
    const ownerSelector = `[data-message-id=${JSON.stringify(invocation[0])}][data-sequence-id="${invocation[1]}"]`;
    const full = transcript.locator(`.assistant-message${ownerSelector} .tool-block${toolSelector}`);
    const compact = transcript.locator(`.compact-tool-card${ownerSelector}${toolSelector}`)
      .getByRole('button', { name: /expand tool detail$/ });
    await full.or(compact).waitFor();
    if (await compact.isVisible()) await compact.click();
    await full.locator('.tool-block-name').getByText('patch', { exact: true }).waitFor();
    await full.locator('.tool-block-status.success').waitFor();
    await assertVisibleMessageOrder(transcript, [...initialExchangeRows(initialMessages), input, invocation, reply]);
    const toolOrder = await userRow.or(full).or(finalRow).evaluateAll(elements => elements
      .map(element => element.classList.contains('tool-block') ? 'patch' : element.id));
    assert.ok(isDeepStrictEqual(toolOrder, [`message-${receipt.messageId}`, 'patch', `message-${receipt.assistantMessageId}`]),
      'the single expanded patch owned by the persisted invocation appears between the edit prompt and final reply');
    const output = full.locator('.tool-block-output');
    await output.waitFor();
    assert.ok((await output.innerText()).includes(path), 'the visible patch result names the fixture file');
    assert.ok((await output.innerText()).includes(changed), 'the visible patch result shows the changed content');
  }

  const editedView = await openCanonicalMember(second, secondExchange.canonicalRoute);
  const { canonicalRoute: _route, href: _href, ...initialBExchange } = secondExchange;
  assert.deepEqual(await readInitialExchange(editedView, exchangeRequestId, { exactlyTwoMessages: false }), initialBExchange);
  await assertVisibleManagedEdit(editedView);
  await editedView.close();

  await discovery.goto(savedURL.href);
  await assertSavedView(discovery, roots);
  await editor.goto(savedURL.href);
  await assertSavedView(editor, roots);

  let abortedArchiveAttempt;
  if (process.platform === 'linux') {
    const tab = await newPage();
    await tab.goto(savedURL.href);
    const directChoice = workspaceRadio(tab, 'Use this checkout');
    await directChoice.check();
    const url = new URL(memberPath, origin).href;
    let body;
    const abortUnsent = async route => {
      if (route.request().method() !== 'POST') return route.fallback();
      body = route.request().postDataJSON();
      await route.abort('failed');
    };
    await tab.route(url, abortUnsent);
    await requestMemberButton(tab).click();
    const alert = memberRegion(tab).getByRole('alert');
    await alert.waitFor();
    assert.ok(/uncertain/i.test(await alert.textContent() ?? '') && await directChoice.isDisabled(),
      'an unsent direct request leaves an uncertain attempt with a locked choice');
    await tab.unroute(url, abortUnsent);
    assert.ok(typeof body?.requestId === 'string' && uuid.test(body.requestId)
      && isDeepStrictEqual(body, { requestId: body.requestId, workspace: 'use_this_checkout' }),
    'the intercepted direct attempt has the expected request identity and choice');
    const beforeArchive = await newPage();
    const [read] = await Promise.all([
      beforeArchive.waitForResponse(response => matches(response, 'GET', memberPath)),
      beforeArchive.goto(savedURL.href),
    ]);
    assert.equal(read.status(), 200, 'fresh member inventory is readable before archive');
    assertMembers(await read.json(), [acceptedMember, first.published, second.published]);
    await beforeArchive.close();
    abortedArchiveAttempt = { tab, body };
  }

  // Hold an otherwise valid draft changing the folder back while another tab archives the Project.
  await editButton.click();
  await rootPath(2).fill(replacementRoot);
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

  const staleMember = await submitMember(staleMemberView);
  assert.equal(staleMember.status(), 404, 'a new member request from a stale tab is refused after archive');
  const staleDraft = staleMember.request().postDataJSON();
  assert.match(staleDraft.requestId, uuid);
  assert.ok(![requestId, first.published.requestId, exchangeRequestId].includes(staleDraft.requestId), 'stale submission was a new request, not a replay');
  assert.deepEqual(staleDraft, { requestId: staleDraft.requestId });
  assert.ok(isDeepStrictEqual(memberCreationPosts, [
    ...creationPostsAtCut, ...(abortedArchiveAttempt ? [abortedArchiveAttempt.body.requestId] : []), staleDraft.requestId,
  ]), 'only the intercepted attempt and stale refusal can add member POSTs before archived retry checks');
  const { error: staleMemberError, notAccepted: staleNotAccepted } = await staleMember.json();
  assert.ok(staleNotAccepted === true, 'the archived member request is definitively not accepted');
  assert.ok(typeof staleMemberError === 'string' && staleMemberError.trim());
  const staleMemberAlert = memberRegion(staleMemberView).getByRole('alert');
  await staleMemberAlert.waitFor();
  assert.ok(await staleMemberAlert.textContent() === staleMemberError, 'the app renders the definite refusal');
  await assertPendingMember(staleMemberView, 1);
  assert.equal(await memberRegion(staleMemberView).locator('[data-member-id]').count(), 3, 'refusal did not show another member');
  if (process.platform === 'linux') {
    await workspaceRadio(staleMemberView, 'Use this checkout').check();
    const earlierRequests = new Set(memberCreationPosts);
    const refusedFresh = await submitMember(staleMemberView);
    assert.equal(refusedFresh.status(), 404, 'a fresh direct choice still cannot reopen an archived Project');
    assert.ok((await refusedFresh.json()).notAccepted === true, 'the fresh direct request is definitively not accepted');
    const freshDraft = refusedFresh.request().postDataJSON();
    assert.ok(
      typeof freshDraft?.requestId === 'string' && uuid.test(freshDraft.requestId)
        && !earlierRequests.has(freshDraft.requestId)
        && isDeepStrictEqual(freshDraft, { requestId: freshDraft.requestId, workspace: 'use_this_checkout' }),
      'definite refusal releases the old attempt for a fresh request identity and workspace choice',
    );
    assert.equal(await memberRegion(staleMemberView).locator('[data-member-id]').count(), 3,
      'neither definite refusal added a member');
  }
  await staleMemberView.close();

  if (abortedArchiveAttempt) {
    const { tab, body } = abortedArchiveAttempt;
    await tab.goto('/new');
    const [archivedReentry] = await Promise.all([
      tab.waitForResponse(response => matches(response, 'GET', projectPath)),
      tab.goto(savedURL.href),
    ]);
    assert.equal(archivedReentry.status(), 404, 'same-tab reentry cannot load the archived blueprint');
    await requestMemberButton(tab).waitFor();
    const members = memberRegion(tab).getByRole('list', { name: 'Accepted Project member requests', exact: true });
    assert.equal(await members.count(), 0, 'archived reentry does not render a saved member list');
    const retry = await submitMember(tab);
    assert.ok(isDeepStrictEqual(retry.request().postDataJSON(), body),
      'the uncertain retry submits the same direct attempt on the same Project');
    assert.equal(retry.status(), 404, 'the previously unsent attempt is refused after archive');
    const refusal = await retry.json();
    assert.ok(refusal.notAccepted === true, 'the server proves the uncertain attempt has no accepted job');

    await requestMemberButton(tab).waitFor({ state: 'hidden' });
    assert.equal(await members.count(), 0, 'resolved archived retry does not render a member list');
    await tab.close();
  }

  const staleEdit = await replace();
  assert.equal(staleEdit.status(), 404, 'stale valid replacement cannot resurrect the archived Project');
  assert.deepEqual(staleEdit.request().postDataJSON(), { roots: changedRoots });
  const { error: staleError } = await staleEdit.json();
  assert.ok(typeof staleError === 'string' && staleError.trim());
  await editAlert.waitFor();
  assert.equal(await editAlert.textContent(), staleError);
  assert.equal(await rootPath(2).inputValue(), replacementRoot, 'stale edit keeps its draft');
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
  assert.equal(await memberRegion(archivedView).count(), 0);
  const archivedMembers = await archivedView.evaluate(async path => {
    const response = await fetch(path, { redirect: 'error', signal: AbortSignal.timeout(5000) });
    return { status: response.status, body: await response.json() };
  }, memberPath);
  assert.equal(archivedMembers.status, 404, 'archive closes the Project member API, not the published conversations');
  assert.ok(archivedMembers.body.error?.trim());
  await archivedView.close();

  async function openCanonicalMember({ published, runtimeId }, canonicalRoute) {
    const tab = await newPage();
    const [read] = await Promise.all([
      tab.waitForResponse(response => matches(response, 'POST', snapshotPath)),
      tab.goto(canonicalRoute),
    ]);
    assert.equal(read.status(), 200, 'the canonical ordinary route opens in a fresh tab');
    const snapshot = await read.json();
    assert.equal(snapshot.product_conversation_id, published.id);
    assert.equal(snapshot.writable_transcript_row_id, runtimeId);
    return tab;
  }

  async function verifyArchivedExchange({ published, runtimeId }, { canonicalRoute, href, ...initialExchange }, edited = false) {
    const alias = await newPage();
    const [resolved] = await Promise.all([
      alias.waitForResponse(response => matches(response, 'POST', snapshotPath)
        && response.request().postDataJSON()?.reference === published.slug),
      alias.goto(href),
    ]);
    assert.equal(resolved.status(), 200, 'the published Project link still resolves after archive');
    const aliasSnapshot = await resolved.json();
    assert.equal(aliasSnapshot.canonical_route, canonicalRoute);
    assert.equal(aliasSnapshot.product_conversation_id, published.id);
    assert.equal(aliasSnapshot.writable_transcript_row_id, runtimeId);
    await alias.close();

    const fresh = await openCanonicalMember({ published, runtimeId }, canonicalRoute);
    assert.deepEqual(await readInitialExchange(fresh, published.requestId, { exactlyTwoMessages: !edited }), initialExchange,
      'archive preserves the same ordered, persisted objective and reply');
    if (edited) await assertVisibleManagedEdit(fresh);
    else await assertVisibleMessageOrder(fresh.getByTestId('product-conversation-transcript'), initialExchangeRows(siblingBeforeEdit.messages));
    const beforeArchiveMessages = edited ? targetAfterEdit.messages : siblingBeforeEdit.messages;
    assert.ok(isDeepStrictEqual((await readRuntimeState(fresh, runtimeId)).messages, beforeArchiveMessages),
      'archive preserves the member’s exact persisted history');
    assert.equal(await panelOf(fresh).count(), 0);
    assert.equal(new URL(fresh.url()).searchParams.has('qualify-project-blueprint'), false);
    await fresh.close();
  }
  await verifyArchivedExchange(first, firstExchange);
  await verifyArchivedExchange(second, secondExchange, true);

  const liveProjectId = retainedBlueprint.id;
  const liveMemberPath = `${endpoint}/${liveProjectId}/members`;
  await activeLink(retainedName).click();
  await discoveryPanel.getByRole('heading', { name: retainedName, exact: true }).waitFor();
  const live = await acceptExchange(discovery, sharedRoot, liveMemberPath);
  assert.ok(
    ![liveProjectId, first.published.id, second.published.id].includes(live.id)
      && ![first.published.requestId, second.published.requestId].includes(live.requestId),
    'the retained Project has a distinct member and creation request',
  );
  const liveURL = discovery.url();
  const { published: livePublished, runtimeId: liveRuntimeId } = await publishExchange(live, liveMemberPath);
  assert.ok(![first.runtimeId, second.runtimeId].includes(liveRuntimeId),
    'the retained Project member has its own runtime');
  async function openRetainedProject(expected, tab) {
    tab ??= await newPage();
    const [read] = await Promise.all([
      tab.waitForResponse(response => matches(response, 'GET', liveMemberPath)),
      tab.goto(liveURL),
    ]);
    assert.equal(read.status(), 200, 'the retained Project member list opens in a fresh tab');
    assertMembers(await read.json(), expected);
    return tab;
  }

  const liveView = await openRetainedProject([livePublished]);
  const liveLink = await publishedLink(memberRegion(liveView), livePublished);
  const { reopened: liveReopened, initialExchange: liveInitialExchange } = await openPublishedInitialExchange(liveView, liveLink, {
    ...livePublished, runtimeId: liveRuntimeId,
  });
  const liveHistoryBeforeReopen = process.platform === 'linux'
    ? (await readRuntimeState(liveReopened, liveRuntimeId)).messages : null;
  await liveReopened.close();

  let directReceipt = {};
  let sharedEdit;
  if (process.platform === 'linux') {
    const composer = await openRetainedProject([livePublished]);
    const managedChoice = workspaceRadio(composer, 'Managed worktree');
    const directChoice = workspaceRadio(composer, 'Use this checkout');
    await managedChoice.waitFor();
    assert.ok(await managedChoice.isChecked(), 'managed worktree is the default member-wide workspace choice');
    await directChoice.check();
    assert.ok(await directChoice.isChecked() && !await managedChoice.isChecked(),
      'direct use replaces the managed choice for the whole member');

    const memberURL = new URL(liveMemberPath, origin).href;
    const retainedPosts = [];
    context.on('request', request => {
      if (request.url() === memberURL && request.method() === 'POST') retainedPosts.push(request.postDataJSON());
    });
    let lostAcceptance;
    const loseAcceptedResponse = async route => {
      if (route.request().method() !== 'POST') return route.fallback();
      try {
        const response = await route.fetch({ maxRedirects: 0, timeout: 10000 });
        if (response.status() === 202) lostAcceptance = await response.json();
      } catch {
        // An absent receipt fails the fixed assertion below.
      } finally {
        await route.abort('failed');
      }
    };
    await composer.route(memberURL, loseAcceptedResponse);
    await requestMemberButton(composer).click();
    const uncertain = memberRegion(composer).getByRole('alert');
    await uncertain.waitFor();
    const uncertainty = await uncertain.textContent() ?? '';
    assert.ok(/uncertain/i.test(uncertainty) && /retry/i.test(uncertainty),
      'a lost accepted response prompts an identical retry rather than a fresh choice');
    await composer.unroute(memberURL, loseAcceptedResponse);
    assert.ok(
      lostAcceptance?.status === 'pending' && retainedPosts.length === 1
        && isDeepStrictEqual(retainedPosts[0], { requestId: lostAcceptance.requestId, workspace: 'use_this_checkout' }),
      'the server accepted exactly one direct request before its browser response was dropped',
    );

    await panelOf(composer).getByRole('button', { name: 'Edit Project blueprint', exact: true }).click();
    await panelOf(composer).getByRole('button', { name: 'Cancel edit', exact: true }).click();
    await directChoice.waitFor();
    assert.ok(await directChoice.isChecked(), 'returning from Edit retains the uncertain direct choice');
    async function editRetainedFirstRoot(tab, kind, location, wantedRoots) {
      const panel = panelOf(tab);
      await panel.getByRole('button', { name: 'Edit Project blueprint', exact: true }).click();
      await panel.getByRole('combobox', { name: 'Root 1 type', exact: true }).selectOption(kind);
      await panel.getByRole('textbox', { name: 'Root 1 path', exact: true }).fill(location);
      const [saved] = await Promise.all([
        tab.waitForResponse(response => matches(response, 'PUT', `${endpoint}/${liveProjectId}`)),
        panel.getByRole('button', { name: 'Save blueprint changes', exact: true }).click(),
      ]);
      assert.equal(saved.status(), 200, 'the retained Project recipe edit succeeds');
      assert.ok(isDeepStrictEqual(await saved.json(), { ...retainedBlueprint, roots: wantedRoots }),
        'the retained Project saves the exact ordered recipe');
      await panel.getByRole('button', { name: 'Edit Project blueprint', exact: true }).waitFor();
    }
    await editRetainedFirstRoot(composer, 'directory', replacementRoot, [
      { kind: 'directory', location: replacementRoot }, { kind: 'directory', location: sharedRoot },
    ]);
    const knownRow = memberRegion(composer).locator(`[data-member-id="${lostAcceptance.id}"]`);
    await knownRow.getByText(`Direct Git: ${gitRoot}`, { exact: true }).waitFor();
    assert.ok(await directChoice.isChecked() && await directChoice.isDisabled(),
      'the folders-only recipe retains the locked direct choice for the unresolved attempt');

    const contradictKnownCapture = async route => {
      if (route.request().method() !== 'POST') return route.fallback();
      try {
        const response = await route.fetch({ maxRedirects: 0, timeout: 10000 });
        if (response.status() !== 202) return await route.fulfill({ response });
        const accepted = await response.json();
        const conflicting = { ...accepted, roots: [accepted.roots[0], { ...accepted.roots[1], location: replacementRoot }] };
        await route.fulfill({ status: 202, json: conflicting });
      } catch {
        await route.abort('failed');
      }
    };
    await composer.route(memberURL, contradictKnownCapture);
    const contradiction = await submitMember(composer, liveMemberPath);
    await composer.unroute(memberURL, contradictKnownCapture);
    assert.equal(contradiction.status(), 202, 'a contradictory but structured receipt arrives as an acceptance');
    assert.ok(isDeepStrictEqual(await contradiction.json().catch(() => null), {
      ...lostAcceptance, roots: [lostAcceptance.roots[0], { kind: 'shared_folder', location: replacementRoot }],
    }), 'the contradictory receipt changes only the known shared folder capture');
    await uncertain.filter({ hasText: /uncertain/i })
      .filter({ hasText: 'Inconsistent Project member receipt' }).waitFor();
    assert.ok(await directChoice.isChecked() && await directChoice.isDisabled(),
      'a contradictory known receipt keeps the saved direct attempt locked');

    const savedAttempt = await composer.evaluate(({ projectId, requestId }) =>
      Object.entries(sessionStorage).find(([, value]) => {
        try {
          const entry = JSON.parse(value);
          return entry?.projectId === projectId && entry.requestId === requestId && entry.workspace === 'use_this_checkout';
        } catch {
          return false;
        }
      }) ?? null, { projectId: liveProjectId, requestId: lostAcceptance.requestId });
    assert.ok(savedAttempt !== null, 'the browser has saved the genuine direct attempt for replay');

    const beforeRetry = await openRetainedProject([livePublished, lostAcceptance]);
    await beforeRetry.close();
    await composer.goto('/new');
    const failInventory = route => route.request().method() === 'GET'
      ? route.fulfill({ status: 503, json: { error: 'Project member inventory unavailable.' } })
      : route.fallback();
    await composer.route(memberURL, failInventory);
    const [initialInventory] = await Promise.all([
      composer.waitForResponse(response => matches(response, 'GET', liveMemberPath)),
      composer.goto(liveURL),
    ]);
    assert.equal(initialInventory.status(), 503, 'the retry tab cannot load its initial member inventory');
    await directChoice.waitFor();
    assert.ok(await directChoice.isChecked(), 'same-tab Project reentry retains the uncertain direct choice');

    let actualReplay;
    const corruptAcceptedRoots = async route => {
      if (route.request().method() !== 'POST') return route.fallback();
      try {
        const response = await route.fetch({ maxRedirects: 0, timeout: 10000 });
        if (response.status() !== 202) return await route.fulfill({ response });
        actualReplay = await response.json();
        await route.fulfill({ status: 202, json: { ...actualReplay, roots: [null] } });
      } catch {
        await route.abort('failed');
      }
    };
    await composer.route(memberURL, corruptAcceptedRoots);
    const malformed = await submitMember(composer, liveMemberPath);
    await composer.unroute(memberURL, corruptAcceptedRoots);
    assert.equal(malformed.status(), 202, 'the browser receives a malformed acceptance with HTTP 202');
    const malformedReceipt = await malformed.json().catch(() => null);
    assert.ok(
      isDeepStrictEqual(actualReplay, lostAcceptance)
        && isDeepStrictEqual(malformedReceipt, { ...lostAcceptance, roots: [null] }),
      'the intercepted replay changes only the accepted receipt roots',
    );
    await uncertain.filter({ hasText: /uncertain/i })
      .filter({ hasText: 'Invalid Project member receipt' }).waitFor();
    assert.ok(await directChoice.isChecked() && await directChoice.isDisabled()
      && await managedChoice.isDisabled(), 'a malformed acceptance keeps the uncertain direct choice locked');

    const receiptRows = memberRegion(composer).locator('[data-member-id]');
    assert.equal(await receiptRows.count(), 0, 'the retry tab has no previously loaded member rows');
    const [refresh, direct] = await Promise.all([
      composer.waitForResponse(response => matches(response, 'GET', liveMemberPath)),
      acceptExchange(composer, sharedRoot, liveMemberPath, 'use_this_checkout'),
    ]);
    assert.equal(refresh.status(), 503, 'member inventory remains unavailable after the valid replay');
    await memberRegion(composer).getByRole('status')
      .filter({ hasText: 'Full member inventory is unavailable or loading' }).waitFor();
    const receiptRow = memberRegion(composer).locator(`[data-member-id="${direct.id}"]`);
    await receiptRow.getByRole('status').filter({ hasText: 'Pending — conversation not available yet' }).waitFor();
    assert.equal(await receiptRows.count(), 1, 'the retry tab shows only the genuine replay receipt');
    assert.ok(isDeepStrictEqual(
      await receiptRow.getByRole('list', { name: 'Captured workspace roots' }).getByRole('listitem').allTextContents(),
      [`Direct Git: ${gitRoot}`, `Shared folder: ${sharedRoot}`],
    ), 'the visible replay receipt retains both captured roots in order');
    await composer.unroute(memberURL, failInventory);
    assert.ok(
      isDeepStrictEqual(direct, lostAcceptance) && retainedPosts.length === 4
        && retainedPosts.every(post => isDeepStrictEqual(post, retainedPosts[0])),
      'all retries submit the identical Project request and the final retry returns its existing capture',
    );
    await memberRegion(composer).getByRole('radiogroup', { name: 'Workspace for this member', exact: true })
      .waitFor({ state: 'hidden' });
    // Observe the fresh draft without forwarding it or allocating another durable member.
    const refuseFreshDraft = route => route.request().method() === 'POST'
      ? route.fulfill({ status: 503, json: { error: 'Injected fresh member submission failure.' } })
      : route.fallback();
    await composer.route(memberURL, refuseFreshDraft);
    const fresh = await submitMember(composer, liveMemberPath);
    assert.equal(fresh.status(), 503, 'the fresh folders-only POST is intercepted before admission');
    const freshDraft = fresh.request().postDataJSON();
    assert.ok(
      typeof freshDraft?.requestId === 'string' && uuid.test(freshDraft.requestId)
        && ![direct.requestId, live.requestId, requestId, first.published.requestId, second.published.requestId].includes(freshDraft.requestId)
        && isDeepStrictEqual(freshDraft, { requestId: freshDraft.requestId }),
      'a fresh folders-only member uses a new request ID and does not send a hidden direct choice',
    );
    await composer.close();
    const afterRetry = await openRetainedProject([livePublished, direct]);
    // Reuse the actual saved attempt in disposable tabs; only the inventory GET is synthetic.
    const { slug: _publishedSlug, ...publishedCapture } = livePublished;
    for (const { members, remainsIncomplete } of [
      { members: [direct], remainsIncomplete: true },
      { members: [{ ...publishedCapture, status: 'pending' }, direct], remainsIncomplete: false },
    ]) {
      const staleTab = await newPage();
      await staleTab.goto('/new');
      await staleTab.evaluate(([key, value]) => sessionStorage.setItem(key, value), savedAttempt);
      await openRetainedProject([livePublished, direct], staleTab);
      const staleRegion = memberRegion(staleTab);
      await publishedLink(staleRegion, livePublished);
      const incomplete = staleRegion.getByRole('status')
        .filter({ hasText: 'Full member inventory is unavailable or loading' });
      let releaseRefresh;
      const refreshGate = new Promise(resolve => { releaseRefresh = resolve; });
      await staleTab.route(memberURL, async route => {
        if (route.request().method() !== 'GET') return route.fallback();
        await refreshGate;
        return route.fulfill({ status: 200, json: { members } });
      });
      const [refreshed] = await Promise.all([
        staleTab.waitForResponse(response => matches(response, 'GET', liveMemberPath)),
        (async () => {
          try {
            const replay = await acceptExchange(staleTab, sharedRoot, liveMemberPath, 'use_this_checkout');
            assert.ok(isDeepStrictEqual(replay, direct), 'the stale-inventory probe receives a genuine existing receipt');
            await incomplete.waitFor();
          } finally {
            releaseRefresh();
          }
        })(),
      ]);
      assert.equal(refreshed.status(), 200, 'the stale inventory response is delivered');
      const completedIncomplete = incomplete.filter({ hasText: 'Refresh complete.' });
      if (remainsIncomplete) {
        await completedIncomplete.waitFor();
      } else {
        await incomplete.waitFor({ state: 'hidden' });
      }
      await publishedLink(staleRegion, livePublished);
      if (remainsIncomplete) {
        assert.ok(await completedIncomplete.isVisible(), 'the omitted member leaves the completed inventory incomplete');
      }
      assert.equal(await staleRegion.locator('[data-member-id]').count(), 2,
        'stale inventory neither removes nor duplicates a known published member');
      await staleTab.close();
    }
    assert.ok(retainedPosts.length === 7
      && retainedPosts.slice(5).every(post => isDeepStrictEqual(post, retainedPosts[0])),
    'both stale-inventory probes replay the original direct request without creating a new one');
    await (await openRetainedProject([livePublished, direct])).close();
    await editRetainedFirstRoot(afterRetry, 'git_checkout', gitRoot, retainedBlueprint.roots);
    assert.ok(
      ![liveProjectId, live.id, first.published.id, second.published.id].includes(direct.id)
        && ![live.requestId, first.published.requestId, second.published.requestId].includes(direct.requestId),
      'direct use has its own product and request identity',
    );
    const { published: directPublished, runtimeId: directRuntimeId } = await publishExchange(direct, liveMemberPath);
    assert.ok(![liveRuntimeId, first.runtimeId, second.runtimeId].includes(directRuntimeId),
      'the direct member has its own runtime');
    const { messages: directHistoryBeforeReopen } = await readRuntimeState(afterRetry, directRuntimeId);

    const privateObjective = 'Project member: explain this saved workspace.';
    const privateMemberPath = `/api/private/projects/${liveProjectId}/members`;
    const privateMemberURL = new URL(privateMemberPath, origin).toString();
    const privatePosts = [];
    context.on('request', request => {
      if (new URL(request.url()).pathname === privateMemberPath && request.method() === 'POST') privatePosts.push(request.postDataJSON());
    });
    const privateView = await openRetainedProject([livePublished, directPublished]);
    const privateRegion = memberRegion(privateView);
    await privateRegion.getByRole('radio', { name: 'Use this checkout', exact: true }).check();
    await privateRegion.getByLabel('First objective (private qualification)').fill(privateObjective);
    let privateLostAcceptance;
    let privateInterceptionError;
    const losePrivateResponse = async route => {
      if (route.request().method() !== 'POST') return route.fallback();
      try {
        const response = await route.fetch({ maxRedirects: 0, timeout: 180000 });
        if (response.status() === 202) privateLostAcceptance = await response.json();
      } catch (error) {
        privateInterceptionError = error;
      } finally {
        await route.abort('failed');
      }
    };
    await privateView.route(privateMemberURL, losePrivateResponse);
    await privateRegion.getByRole('button', { name: 'Request Project member', exact: true }).click();
    await privateRegion.getByRole('alert').filter({ hasText: /uncertain/i }).waitFor({ timeout: 210000 });
    await privateView.unroute(privateMemberURL, losePrivateResponse);
    assert.equal(privateInterceptionError, undefined, 'the private acceptance interception succeeded');
    assert.equal(privateLostAcceptance?.status, 'published', 'the manager completed before its response was lost');
    await privateView.goto('/new');
    await privateView.goto(liveURL);
    const restoredObjective = privateRegion.getByLabel('First objective (private qualification)');
    await restoredObjective.waitFor();
    assert.equal(await restoredObjective.inputValue(), privateObjective, 'same-tab reentry restores the uncertain objective');
    assert.ok(await restoredObjective.isDisabled(), 'the uncertain objective cannot be changed');
    const [privateResponse] = await Promise.all([
      privateView.waitForResponse(response => matches(response, 'POST', privateMemberPath), { timeout: 180000 }),
      privateRegion.getByRole('button', { name: 'Request Project member', exact: true }).click(),
    ]);
    assert.equal(privateResponse.status(), 202, 'the saved Project objective is retried through the private manager');
    const privatePublished = await privateResponse.json();
    assert.deepEqual(privatePublished, privateLostAcceptance, 'the UI retry retains the accepted identity');
    assert.deepEqual(privatePosts.slice(-2), [privateResponse.request().postDataJSON(), privateResponse.request().postDataJSON()],
      'lost response and UI retry use the same request, workspace, and objective');
    assert.equal(privatePublished.status, 'published');
    assert.deepEqual(privateResponse.request().postDataJSON(), {
      requestId: privatePublished.requestId, workspace: 'use_this_checkout', objective: privateObjective,
    });
    const privateLink = await publishedLink(privateRegion, privatePublished);
    const [privateSnapshotResponse] = await Promise.all([
      privateView.waitForResponse(response => matches(response, 'POST', snapshotPath)),
      privateLink.click(),
    ]);
    assert.equal(privateSnapshotResponse.status(), 200);
    const privateSnapshot = await privateSnapshotResponse.json();
    assert.equal(privateSnapshot.product_conversation_id, privatePublished.id);
    const privateRuntimeId = privateSnapshot.writable_transcript_row_id;
    assert.ok(privateRuntimeId && ![liveRuntimeId, directRuntimeId].includes(privateRuntimeId));
    await privateView.waitForFunction(async ({ runtimeId, requestId }) => {
      const response = await fetch(`/api/test/projects/blueprints/runtime-state/${encodeURIComponent(runtimeId)}`);
      if (!response.ok) return false;
      const state = await response.json();
      return state.privateManagerIdle && state.steeringQueue.length === 0
        && state.messages.length === 2
        && state.messages.some(row => row[0] === requestId && row[2] === 'user')
        && state.messages.some(row => row[2] === 'agent');
    }, { runtimeId: privateRuntimeId, requestId: privatePublished.requestId }, { timeout: 180000 });
    const privateExchange = await readInitialExchange(privateView, privatePublished.requestId, { objective: privateObjective });
    const privateBeforeReopen = await readRuntimeState(privateView, privateRuntimeId);
    assert.ok(privateBeforeReopen.messages.some(row => row[0] === privateExchange.assistantMessageId && row[2] === 'agent'),
      'the rendered assistant reply is the persisted agent message');
    assert.equal(privateBeforeReopen.privateManagerHandle, true, 'the server manager owns the private runtime');
    async function replayPrivateMember(tab) {
      return tab.evaluate(async ({ path, requestId, objective }) => {
        const response = await fetch(path, {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ requestId, workspace: 'use_this_checkout', objective }),
        });
        return { status: response.status, body: await response.json() };
      }, { path: privateMemberPath, requestId: privatePublished.requestId, objective: privateObjective });
    }
    const replayBeforeReopen = await replayPrivateMember(privateView);
    assert.equal(replayBeforeReopen.status, 202);
    assert.deepEqual(replayBeforeReopen.body, privatePublished, 'same-request replay retains the published identity');
    assert.deepEqual((await readRuntimeState(privateView, privateRuntimeId)).messages, privateBeforeReopen.messages,
      'same-request replay does not duplicate the exchange');
    const privateRoute = new URL(privateView.url()).pathname;
    const directCreationPostsAtCut = [...memberCreationPosts];
    await Promise.all(context.pages().map(tab => tab.close()));
    await pauseForServerReopen({
      phase: 'direct-published', requestId: direct.requestId, memberId: direct.id, runtimeId: directRuntimeId,
      privateRequestId: privatePublished.requestId, privateMemberId: privatePublished.id, privateRuntimeId,
    });
    if (!await ownerAuthenticated()) await loginOwner();
    assert.ok(await ownerAuthenticated(), 'authenticated owner session is required after direct publication reopen');

    const retainedMembers = [livePublished, directPublished, privatePublished];
    const managedView = await openRetainedProject(retainedMembers);
    const managedLink = await publishedLink(memberRegion(managedView), livePublished);
    const managedAfter = await openPublishedInitialExchange(managedView, managedLink, {
      ...livePublished, runtimeId: liveRuntimeId,
    });
    assert.ok(isDeepStrictEqual(managedAfter.initialExchange, liveInitialExchange),
      'the retained managed member renders the same initial exchange after server reopen');
    assert.ok(isDeepStrictEqual((await readRuntimeState(managedAfter.reopened, liveRuntimeId)).messages, liveHistoryBeforeReopen),
      'the retained managed member preserves its exact persisted history after server reopen');
    await managedAfter.reopened.close();

    const directView = await openRetainedProject(retainedMembers);
    const directLink = await publishedLink(memberRegion(directView), directPublished);
    const { reopened: directReopened, canonicalRoute: directRoute } = await openPublishedInitialExchange(directView, directLink, {
      ...directPublished, runtimeId: directRuntimeId,
    });
    assert.ok(isDeepStrictEqual((await readRuntimeState(directReopened, directRuntimeId)).messages, directHistoryBeforeReopen),
      'the direct member preserves its exact persisted history after server reopen');
    await directReopened.close();
    const privateReopened = await openCanonicalMember({ published: privatePublished, runtimeId: privateRuntimeId }, privateRoute);
    assert.deepEqual(await readInitialExchange(privateReopened, privatePublished.requestId, { objective: privateObjective }), privateExchange,
      'the manager exchange is identical after server reopen');
    const privateAfterReopen = await readRuntimeState(privateReopened, privateRuntimeId);
    assert.deepEqual(privateAfterReopen.messages, privateBeforeReopen.messages, 'the manager exchange history is persisted');
    assert.equal(privateAfterReopen.privateManagerHandle, false, 'reopen does not silently start a new private runtime');
    const replayAfterReopen = await replayPrivateMember(privateReopened);
    assert.equal(replayAfterReopen.status, 202);
    assert.deepEqual(replayAfterReopen.body, privatePublished, 'settled replay after reopen retains the same member');
    assert.deepEqual((await readRuntimeState(privateReopened, privateRuntimeId)).messages, privateBeforeReopen.messages,
      'settled replay after reopen does not duplicate the exchange');
    await privateReopened.close();
    const sharedPatch = {
      runtimeId: liveRuntimeId,
      path: '1-shared/qualification-runtime-patch',
      changed: 'shared-runtime-patch-after',
      prompt: 'Edit the shared Project fixture sentinel.',
      replyText: 'Shared fixture edit complete.',
    };
    const sharedResponse = await context.request.post(`${liveMemberPath}/${live.requestId}/edit-shared`, {
      headers: { Authorization: `Bearer ${password}` }, maxRedirects: 0, timeout: 420000,
    });
    assert.equal(sharedResponse.status(), 200, 'the isolated shared patch fixture completes');
    const receipt = await sharedResponse.json().catch(() => null);
    const editedShared = await openCanonicalMember({ published: livePublished, runtimeId: liveRuntimeId }, managedAfter.canonicalRoute);
    const { messages: sharedHistory } = await readRuntimeState(editedShared, liveRuntimeId);
    const sharedProof = assertPersistedEdit(liveHistoryBeforeReopen, sharedHistory, receipt, sharedPatch);
    assert.ok(isDeepStrictEqual(await readInitialExchange(editedShared, live.requestId, { exactlyTwoMessages: false }), liveInitialExchange),
      'the shared patch leaves the original managed exchange visible');
    await assertVisibleEdit(editedShared, receipt, sharedProof, sharedPatch);
    await editedShared.close();
    sharedEdit = {
      runtimeId: receipt.runtimeId, messageId: receipt.messageId, toolUseId: receipt.toolUseId,
      toolMessageId: receipt.toolMessageId, assistantMessageId: receipt.assistantMessageId,
    };

    const freshDirect = await openCanonicalMember({ published: directPublished, runtimeId: directRuntimeId }, directRoute);
    await readInitialExchange(freshDirect, direct.requestId);
    assert.ok(isDeepStrictEqual((await readRuntimeState(freshDirect, directRuntimeId)).messages, directHistoryBeforeReopen),
      'the retained direct sibling preserves its exact persisted history across the shared patch');
    await freshDirect.close();
    assert.ok(isDeepStrictEqual(memberCreationPosts, directCreationPostsAtCut),
      'server reopen, shared patch, and readback did not resubmit creation');
    assert.equal(retainedPosts.length, 7, 'private submissions do not use the fixture creation route');
    assert.equal(privatePosts.length, 4, 'only the UI retry and two explicit private replays resubmitted creation');
    assert.deepEqual(privatePosts, Array(4).fill({ requestId: privatePublished.requestId, workspace: 'use_this_checkout', objective: privateObjective }),
      'every private submission retains the exact same identity and intent across reopen');
    directReceipt = { directRequestId: direct.requestId, directMemberId: direct.id, directRuntimeId };
  }
  assert.deepEqual(ordinaryCreationPosts, [], 'the Project journey never fell back to ordinary conversation creation');
  console.log(JSON.stringify({
    projectId, rejectedName, memberId, requestId, exchangeMemberId, exchangeRequestId,
    archivedAttemptRequestId: staleDraft.requestId,
    ...(abortedArchiveAttempt ? { archivedUncertainRequestId: abortedArchiveAttempt.body.requestId } : {}),
    liveProjectId, liveRequestId: live.requestId, liveMemberId: live.id, liveRuntimeId,
    ...directReceipt,
    managedEdit,
    ...(sharedEdit ? { sharedEdit } : {}),
    slug: second.published.slug, runtimeId: second.runtimeId,
    messageId: secondExchange.messageId, assistantMessageId: secondExchange.assistantMessageId,
    userSequence: secondExchange.userSequence, assistantSequence: secondExchange.assistantSequence,
    exchangeRoots: second.published.roots,
    firstExchangeMemberId: first.published.id, firstExchangeRequestId: first.published.requestId,
    firstExchangeSlug: first.published.slug, firstExchangeRuntimeId: first.runtimeId,
    firstExchangeMessageId: firstExchange.messageId, firstExchangeAssistantMessageId: firstExchange.assistantMessageId,
    firstExchangeUserSequence: firstExchange.userSequence, firstExchangeAssistantSequence: firstExchange.assistantSequence,
    firstExchangeRoots: first.published.roots,
  }));
} finally {
  await browser.close();
}
