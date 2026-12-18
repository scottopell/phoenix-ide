import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { posix } from 'node:path';
import { authenticateOwnedContext } from './history-joint-telemetry.mjs';

// The disposable server owner supplies only auth and real input directories.
// No request routing, storage seeding, or fixtures for Projects or members.
export async function runProjectsOwnedJourney({ browser, baseURL, gitRoot, sharedRoot, futureSharedRoot, replaceAfterAccepted, env = process.env }) {
  const origin = new URL(baseURL);
  assert.ok(gitRoot.startsWith('/') && sharedRoot.startsWith('/') && gitRoot !== sharedRoot,
    'distinct absolute server directories required');
  assert.ok(futureSharedRoot?.startsWith('/') && ![gitRoot, sharedRoot].includes(futureSharedRoot),
    'distinct absolute future shared folder required');
  assert.equal(typeof replaceAfterAccepted, 'function', 'the disposable replacement callback is required');
  const context = await browser.newContext({ baseURL, viewport: { width: 1440, height: 1000 } });
  try {
    await authenticateOwnedContext(context, baseURL, env);
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    const projectName = `Browser Project ${randomUUID()}`;
    await page.goto('/new');
    const scope = page.getByRole('region', { name: 'Project creation' });
    await scope.getByRole('button', { name: 'New Project', exact: true }).click();
    await scope.getByRole('textbox', { name: 'Project name' }).fill(projectName);
    await scope.getByRole('textbox', { name: 'Root 1 path' }).fill(gitRoot);
    await scope.getByRole('button', { name: 'Add root' }).click();
    await scope.getByRole('combobox', { name: 'Root 2 type' }).selectOption('directory');
    await scope.getByRole('textbox', { name: 'Root 2 path' }).fill(sharedRoot);
    const [saved] = await Promise.all([
      page.waitForResponse(response => new URL(response.url()).origin === origin.origin
        && new URL(response.url()).pathname === '/api/private-projects'
        && response.request().method() === 'POST'),
      scope.getByRole('button', { name: 'Save Project', exact: true }).click(),
    ]);
    assert.ok(saved.ok(), 'Project save succeeded');
    const { id: projectId } = await saved.json();
    assert.ok(typeof projectId === 'string' && projectId.length > 0, 'server-assigned Project identity');
    const memberPath = `/api/private-projects/${encodeURIComponent(projectId)}/conversations`;
    const archivePath = `/api/private-projects/${encodeURIComponent(projectId)}/archive`;
    const submissions = [];
    let archivePosts = 0;
    context.on('request', request => {
      const url = new URL(request.url());
      if (url.origin === origin.origin && url.pathname === archivePath && request.method() === 'POST') archivePosts++;
      if (url.origin === origin.origin && request.method() === 'POST'
        && (/^\/api\/private-projects\/[^/]+\/conversations$/.test(url.pathname)
          || url.pathname === '/api/product-conversations/new')) {
        submissions.push({ path: url.pathname, body: request.postData() });
      }
    });

    const projectSelect = scope.getByRole('combobox', { name: 'Project', exact: true });
    const option = projectSelect.locator('option').filter({ hasText: new RegExp(`^${projectName}$`) });
    async function assertSavedOption() {
      await projectSelect.waitFor({ state: 'visible' });
      await option.waitFor({ state: 'attached' });
      assert.equal(await option.getAttribute('value'), projectId, 'Project option uses the server-assigned ID');
    }
    await assertSavedOption();
    await page.reload();

    async function editBlueprintInSecondTab() {
      const editor = await context.newPage();
      try {
        await editor.goto('/new');
        const editorScope = editor.getByRole('region', { name: 'Project creation' });
        const select = editorScope.getByRole('combobox', { name: 'Project', exact: true });
        const openEditor = async () => {
          await select.selectOption(projectId);
          assert.equal(await select.inputValue(), projectId);
          await editorScope.getByRole('button', { name: 'Edit Project blueprint' }).click();
          await editorScope.getByText(/Changes apply only to future conversations/).waitFor();
        };
        await openEditor();
        const path = editorScope.getByRole('textbox', { name: 'Root 2 path' });
        assert.equal(await path.inputValue(), sharedRoot);
        await path.fill(futureSharedRoot);
        const [saved] = await Promise.all([
          editor.waitForResponse(response => new URL(response.url()).origin === origin.origin
            && new URL(response.url()).pathname === `/api/private-projects/${encodeURIComponent(projectId)}/blueprint`
            && response.request().method() === 'PUT'),
          editorScope.getByRole('button', { name: 'Save blueprint', exact: true }).click(),
        ]);
        assert.ok(saved.ok(), 'the private blueprint update succeeded');
        const updated = await saved.json();
        assert.equal(updated.id, projectId, 'edit kept the saved Project identity');
        assert.deepEqual(updated.roots, [
          { kind: 'git_checkout', location: gitRoot },
          { kind: 'directory', location: futureSharedRoot },
        ]);
        await editor.reload();
        await openEditor();
        assert.equal(await path.inputValue(), futureSharedRoot, 'the changed path survives a fresh read');
      } finally {
        await editor.close();
      }
    }

    async function createMember(objective, expectedSharedRoot, replaceServer) {
      await assertSavedOption();
      await projectSelect.selectOption(projectId);
      assert.equal(await projectSelect.inputValue(), projectId, 'selected the persisted Project');
      const managed = scope.getByRole('radio', { name: /Create a managed worktree/ });
      await managed.waitFor();
      assert.equal(await managed.isChecked(), true, 'managed applies to the Git root by default');

      let expectedReceipt;
      const observations = [];
      let resolveTerminal;
      const terminalStatus = new Promise(resolve => { resolveTerminal = resolve; });
      let resolveQueued;
      const queuedStatus = new Promise(resolve => { resolveQueued = resolve; });
      function considerStatus(status) {
        if (!expectedReceipt || status.request_id !== expectedReceipt.request_id
          || status.product_conversation_id !== expectedReceipt.product_conversation_id) return;
        if (status.kind === 'pending' && status.status === 'accepted') resolveQueued(status);
        if (['published', 'failed', 'cancelled', 'historical_published'].includes(status.kind)) resolveTerminal(status);
      }
      async function waitForStatus(promise, phase) {
        let timer;
        try {
          return await Promise.race([promise, new Promise((_, reject) => {
            timer = setTimeout(() => reject(new Error(`${phase} status timeout for ${expectedReceipt.request_id}`)), 45000);
          })]);
        } finally {
          clearTimeout(timer);
        }
      }
      async function observeStatus(response) {
        const url = new URL(response.url());
        if (url.origin !== origin.origin || !url.pathname.startsWith('/api/product-conversations/creation/')
          || response.request().method() !== 'GET' || !response.ok()) return;
        try {
          const status = await response.json();
          observations.push(status);
          considerStatus(status);
        } catch { /* A non-JSON response is not a creation observation. */ }
      }
      await page.locator('textarea.new-conv-textarea:visible').fill(objective);
      page.on('response', observeStatus);
      try {
        const [accepted] = await Promise.all([
          page.waitForResponse(response => new URL(response.url()).origin === origin.origin
            && new URL(response.url()).pathname === memberPath
            && response.request().method() === 'POST'),
          page.getByRole('button', { name: 'Send', exact: true }).click(),
        ]);
        assert.equal(accepted.status(), 202, 'durable acceptance receipt');
        const receipt = await accepted.json();
        assert.ok(receipt.product_conversation_id && receipt.request_id, 'receipt carries both identities');
        expectedReceipt = receipt;
        observations.forEach(considerStatus);
        if (replaceServer) {
          const before = await waitForStatus(Promise.race([queuedStatus, terminalStatus]), 'before replacement');
          assert.equal(before.kind, 'pending', 'the original accepted member has not been published');
          await page.getByText('Queued…', { exact: true }).filter({ visible: true }).waitFor();
          assert.equal(new URL(page.url()).pathname, '/new', 'the app is still observing the original request');
          await editBlueprintInSecondTab();
          assert.equal(new URL(page.url()).pathname, '/new', 'B remains on the original tab before replacement');
          await page.getByText('Queued…', { exact: true }).filter({ visible: true }).waitFor();
          await replaceServer({ requestId: receipt.request_id, productConversationId: receipt.product_conversation_id });
        }
        const status = await waitForStatus(terminalStatus, 'creation terminal');
        if (status.kind !== 'published') {
          const detail = String(status.error || '').replaceAll(env.HISTORY_AUTH_HOME, '<isolated-home>');
          throw new Error(`creation ${status.kind} at ${status.provisioning_stage || 'unknown'}: ${detail}`);
        }

        const productConversationId = receipt.product_conversation_id;
        const membership = await inspectPublishedMember(productConversationId, objective, expectedSharedRoot);
        const route = new URL(page.url()).pathname;
        assert.ok(route.startsWith('/c/'), 'opened the ordinary published conversation');
        assert.equal(route, new URL(status.canonical_route, origin).pathname, 'the app opened the published canonical route');
        await page.reload();
        assert.deepEqual(await inspectPublishedMember(productConversationId, objective, expectedSharedRoot), membership,
          'reload reads the same member and realized workspace');
        assert.equal(new URL(page.url()).pathname, route, 'reload keeps the ordinary conversation route');
        return { requestId: receipt.request_id, productConversationId, membership };
      } finally {
        page.off('response', observeStatus);
      }
    }

    async function inspectPublishedMember(productConversationId, objective, expectedSharedRoot, archived = false) {
      const membership = page.getByRole('region', { name: 'Project membership', exact: true })
        .and(page.locator(`[data-product-conversation-id="${productConversationId}"]`));
      await membership.waitFor({ state: 'visible', timeout: 45000 });
      const archivedLabel = membership.getByText('(archived Project)', { exact: true });
      if (archived) await archivedLabel.waitFor({ timeout: 45000 });
      await membership.getByText(projectName, { exact: !archived }).waitFor({ timeout: 45000 });
      assert.equal(await archivedLabel.count(), archived ? 1 : 0, 'archive label matches open member context');
      await page.getByText(objective, { exact: true }).first().waitFor();
      assert.equal(await membership.getAttribute('data-project-id'), projectId);
      assert.equal(await membership.getAttribute('data-product-conversation-id'), productConversationId);
      const cwd = await membership.getByTestId('project-workspace-cwd').innerText();
      assert.ok(cwd.startsWith('/'), 'persisted workspace cwd');
      const roots = membership.getByRole('listitem');
      assert.equal(await roots.count(), 2, 'persisted ordered roots');
      const readRoot = async (index) => ({
        configured: await roots.nth(index).getByTestId('project-configured-root').innerText(),
        exposed: await roots.nth(index).getByTestId('project-exposed-root').innerText(),
        kind: await roots.nth(index).getByTestId('project-root-kind').innerText(),
      });
      const git = await readRoot(0);
      const shared = await readRoot(1);
      assert.equal(git.configured, gitRoot);
      assert.equal(git.kind, 'Managed worktree');
      assert.equal(shared.configured, expectedSharedRoot);
      assert.equal(shared.kind, 'Shared directory');
      for (const root of [git, shared]) {
        assert.equal(posix.dirname(root.exposed), cwd, 'composed exposure is a child of the realized workspace');
        assert.notEqual(root.exposed, root.configured, 'exposure is distinct from its source folder');
      }
      assert.notEqual(git.exposed, shared.exposed, 'ordered roots have distinct exposures');
      assert.equal(new URL(page.url()).origin, origin.origin);
      return {
        project_id: projectId,
        archived,
        name: projectName,
        cwd,
        roots: [
          { kind: 'git_checkout', location: git.configured, exposure_path: git.exposed },
          { kind: 'directory', location: shared.configured, exposure_path: shared.exposed },
        ],
      };
    }

    const objectiveA = 'Verify Project member A uses its saved workspace.';
    const objectiveB = 'Verify Project member B uses its saved workspace.';
    const objectiveC = 'Verify Project member C uses the edited shared folder.';
    const memberA = await createMember(objectiveA, sharedRoot);
    await page.goto('/new');
    const memberB = await createMember(objectiveB, sharedRoot, replaceAfterAccepted);
    await page.goto('/new');
    const memberC = await createMember(objectiveC, futureSharedRoot);
    const members = [memberA, memberB, memberC];
    assert.equal(new Set(members.map(member => member.requestId)).size, 3, 'independent creation requests');
    assert.equal(new Set(members.map(member => member.productConversationId)).size, 3, 'distinct published products');
    assert.equal(new Set(members.map(member => member.membership.cwd)).size, 3, 'separate composed workspaces');
    assert.equal(new Set(members.flatMap(member => member.membership.roots.map(root => root.exposure_path))).size,
      6, 'each workspace has its own root exposures');

    const group = scope.getByRole('region', { name: projectName, exact: true });
    function memberLink(member) {
      return group.getByRole('link').and(group.locator(`a[href="/c/${encodeURIComponent(member.productConversationId)}"]`));
    }
    async function assertGroupedMembers() {
      await group.getByRole('heading', { name: projectName, exact: true }).waitFor();
      assert.equal(await group.getAttribute('data-project-id'), projectId, 'group uses the saved Project ID');
      for (const member of members) await memberLink(member).waitFor();
      assert.equal(await group.getByRole('link').count(), 3, 'the persisted group contains exactly A, B, and C');
    }
    await page.goto('/new');
    await assertGroupedMembers();
    await page.reload();
    const memberCases = [
      [memberA, objectiveA, sharedRoot],
      [memberB, objectiveB, sharedRoot],
      [memberC, objectiveC, futureSharedRoot],
    ];
    for (const [index, [member, objective, expectedRoot]] of memberCases.entries()) {
      if (index !== 0) await page.goto('/new');
      await assertGroupedMembers();
      await memberLink(member).click();
      assert.deepEqual(await inspectPublishedMember(member.productConversationId, objective, expectedRoot), member.membership,
        'each grouped member reopens with its original membership and workspace');
    }
    assert.deepEqual(submissions.map(({ path, body }) => ({ path, requestId: JSON.parse(body)?.request_id })),
      members.map(member => ({ path: memberPath, requestId: member.requestId })),
      'the app submitted A, B, and C exactly once each, with no fallback or replacement request');
    await page.goto('/new');
    await assertGroupedMembers();
    await assertSavedOption();
    const dialog = page.getByTitle(`Archive ${projectName}?`, { exact: true });
    const archiveButton = group.getByRole('button', { name: 'Archive Project', exact: true });
    await archiveButton.click();
    await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
    await dialog.waitFor({ state: 'detached' });
    assert.equal(archivePosts, 0, 'cancelling the confirmation did not archive');
    await page.reload();
    await assertSavedOption();
    await assertGroupedMembers();

    const stale = await context.newPage();
    let rejectedRequestId;
    try {
      stale.setDefaultTimeout(15000);
      await stale.goto('/new');
      const staleScope = stale.getByRole('region', { name: 'Project creation' });
      await staleScope.getByRole('combobox', { name: 'Project', exact: true }).selectOption(projectId);
      await staleScope.getByRole('button', { name: 'Edit Project blueprint' }).click();
      await staleScope.getByRole('textbox', { name: 'Root 2 path' }).fill(sharedRoot);

      await archiveButton.click();
      const [archived] = await Promise.all([
        page.waitForResponse(response => new URL(response.url()).origin === origin.origin
          && new URL(response.url()).pathname === archivePath && response.request().method() === 'POST'),
        dialog.getByRole('button', { name: 'Archive Project', exact: true }).click(),
      ]);
      assert.equal(archived.status(), 204, 'confirmed archive succeeded');
      await option.waitFor({ state: 'detached' });
      await page.reload();
      await projectSelect.waitFor({ state: 'visible' });
      await scope.getByRole('button', { name: 'New Project', exact: true }).waitFor();
      assert.equal(await option.count(), 0, 'archived Project remains unavailable for new conversations after reload');
      assert.equal(await group.count(), 0, 'archived Project is absent from active grouping');
      assert.equal(await page.getByText('(archived Project)', { exact: true }).count(), 0);

      const [edit] = await Promise.all([
        stale.waitForResponse(response => new URL(response.url()).origin === origin.origin
          && new URL(response.url()).pathname === `/api/private-projects/${encodeURIComponent(projectId)}/blueprint`
          && response.request().method() === 'PUT'),
        staleScope.getByRole('button', { name: 'Save blueprint', exact: true }).click(),
      ]);
      assert.equal(edit.status(), 404, 'stale blueprint edit is rejected');
      await staleScope.getByRole('alert').filter({ hasText: 'active Project not found' }).waitFor();
      await staleScope.getByRole('button', { name: 'Cancel', exact: true }).click();

      await stale.locator('textarea.new-conv-textarea:visible').fill('Reject new membership in an archived Project.');
      const [rejected] = await Promise.all([
        stale.waitForResponse(response => new URL(response.url()).origin === origin.origin
          && new URL(response.url()).pathname === memberPath && response.request().method() === 'POST'),
        stale.getByRole('button', { name: 'Send', exact: true }).click(),
      ]);
      assert.equal(rejected.status(), 400, 'stale creation is rejected without acceptance');
      const rejection = await rejected.json();
      assert.equal(rejection.product_conversation_id, undefined, 'rejection is not a creation receipt');
      rejectedRequestId = rejected.request().postDataJSON().request_id;
      assert.ok(rejectedRequestId && !members.some(member => member.requestId === rejectedRequestId));
      await stale.getByText('Project is missing or archived', { exact: true }).filter({ visible: true }).waitFor();
      assert.equal(new URL(stale.url()).pathname, '/new');
    } finally {
      await stale.close();
    }

    assert.equal(archivePosts, 1, 'only the confirmed archive reached the server');
    assert.deepEqual(submissions.map(({ path, body }) => ({ path, requestId: JSON.parse(body)?.request_id })),
      [...members.map(member => member.requestId), rejectedRequestId].map(requestId => ({ path: memberPath, requestId })),
      'three original submissions and exactly one separate stale attempt');

    const sidebar = page.locator('.sidebar-list:visible');
    const openRow = member => sidebar.locator(`li[data-product-conversation-id="${member.productConversationId}"]`);
    const tabs = page.locator('.sidebar-lifecycle-tabs:visible');
    await tabs.getByRole('button', { name: /^Open/ }).click();
    await tabs.getByRole('button', { name: /^Open/, pressed: true }).waitFor();
    for (const [member, objective, expectedRoot] of memberCases) {
      await openRow(member).locator('button.conv-item-main').click();
      const membership = await inspectPublishedMember(member.productConversationId, objective, expectedRoot, true);
      assert.deepEqual(membership, { ...member.membership, archived: true },
        'archive leaves the ordinary Open member and realized workspace intact');
      member.membership = membership;
    }
    const followUp = '[[scenario:project-managed-git-patch]] Verify tool execution in the archived member workspace.';
    const patchCall = page.getByLabel('Conversation transcript').locator('.tool-block[data-tool-id]').filter({
      has: page.locator('.tool-block-header .tool-block-name', { hasText: /^patch$/ }),
    });
    const completedPatch = patchCall.filter({ has: page.locator('.tool-block-header .tool-block-status.success') });
    const followUpMessage = page.getByLabel('Conversation transcript').getByText(followUp, { exact: true });
    const goToOpenMember = async ([member, objective, expectedRoot]) => {
      await openRow(member).locator('button.conv-item-main').click();
      assert.deepEqual(await inspectPublishedMember(member.productConversationId, objective, expectedRoot, true), member.membership);
    };

    await goToOpenMember(memberCases[0]);
    assert.equal(await followUpMessage.count(), 0, 'A has not received the follow-up yet');
    assert.equal(await patchCall.count(), 0, 'A has not run the follow-up patch yet');
    await page.locator('textarea#message-input:visible').fill(followUp);
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await followUpMessage.waitFor();
    await completedPatch.waitFor({ timeout: 45000 });
    const toolId = await completedPatch.getAttribute('data-tool-id');
    assert.ok(toolId, 'the completed patch has a durable tool ID');

    await page.reload();
    await inspectPublishedMember(memberA.productConversationId, objectiveA, sharedRoot, true);
    await followUpMessage.waitFor();
    await completedPatch.waitFor({ timeout: 45000 });
    assert.equal(await completedPatch.getAttribute('data-tool-id'), toolId, 'A reload preserved the completed patch result');

    await goToOpenMember(memberCases[1]);
    assert.equal(await followUpMessage.count(), 0, 'B has no copy of A’s follow-up');
    assert.equal(await patchCall.count(), 0, 'B has no copy of A’s patch call or result');

    await page.goto('/new');
    await tabs.getByRole('button', { name: /^History/ }).click();
    await tabs.locator('button[aria-pressed="true"]').filter({ hasText: 'History' }).waitFor();
    for (const member of members) await openRow(member).waitFor({ state: 'detached' });
    assert.equal(await page.getByText('(archived Project)', { exact: true }).count(), 0, 'no archived header outside member context');
    return { projectId, members, rejectedRequestId, toolId };
  } finally {
    await context.close();
  }
}
