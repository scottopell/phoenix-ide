import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { posix } from 'node:path';
import { authenticateOwnedContext } from './history-joint-telemetry.mjs';

// The disposable server owner supplies only auth and real input directories.
// No request routing, storage seeding, or fixtures for Projects or members.
export async function runProjectsOwnedJourney({ browser, baseURL, gitRoot, sharedRoot, env = process.env }) {
  const origin = new URL(baseURL);
  assert.ok(gitRoot.startsWith('/') && sharedRoot.startsWith('/') && gitRoot !== sharedRoot,
    'distinct absolute server directories required');
  const context = await browser.newContext({ baseURL, viewport: { width: 1440, height: 1000 } });
  try {
    await authenticateOwnedContext(context, baseURL, env);
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    const projectName = `Browser Project ${randomUUID()}`;
    const objective = 'Verify the Project member uses its saved workspace.';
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

    const projectSelect = scope.getByRole('combobox', { name: 'Project', exact: true });
    const option = projectSelect.locator('option').filter({ hasText: new RegExp(`^${projectName}$`) });
    async function assertSavedOption() {
      await projectSelect.waitFor({ state: 'visible' });
      await option.waitFor({ state: 'attached' });
      assert.equal(await option.getAttribute('value'), projectId, 'Project option uses the server-assigned ID');
    }
    await assertSavedOption();
    await page.reload();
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
    function considerStatus(status) {
      if (expectedReceipt && status.request_id === expectedReceipt.request_id
        && status.product_conversation_id === expectedReceipt.product_conversation_id
        && ['published', 'failed', 'cancelled', 'historical_published'].includes(status.kind)) resolveTerminal(status);
    }
    page.on('response', async response => {
      const url = new URL(response.url());
      if (url.origin !== origin.origin || !url.pathname.startsWith('/api/product-conversations/creation/')
        || response.request().method() !== 'GET' || !response.ok()) return;
      try {
        const status = await response.json();
        observations.push(status);
        considerStatus(status);
      } catch { /* A non-JSON response is not a creation observation. */ }
    });
    await page.locator('textarea.new-conv-textarea:visible').fill(objective);
    const receiptResponse = page.waitForResponse(response =>
      new URL(response.url()).origin === origin.origin
      && new URL(response.url()).pathname === `/api/private-projects/${encodeURIComponent(projectId)}/conversations`
      && response.request().method() === 'POST');
    await page.getByRole('button', { name: 'Send', exact: true }).click();
    const accepted = await receiptResponse;
    assert.equal(accepted.status(), 202, 'durable acceptance receipt');
    const receipt = await accepted.json();
    assert.ok(receipt.product_conversation_id && receipt.request_id, 'receipt carries both identities');
    expectedReceipt = receipt;
    observations.forEach(considerStatus);
    const status = await Promise.race([
      terminalStatus,
      new Promise((_, reject) => setTimeout(() => reject(new Error('creation terminal status timeout')), 45000).unref()),
    ]);
    if (status.kind !== 'published') {
      const detail = String(status.error || '').replaceAll(env.HOME, '<isolated-home>');
      throw new Error(`creation ${status.kind} at ${status.provisioning_stage || 'unknown'}: ${detail}`);
    }

    async function inspectPublishedMember() {
      const membership = page.getByRole('region', { name: 'Project membership' });
      await membership.getByText(projectName, { exact: true }).waitFor({ timeout: 45000 });
      await page.getByText(objective, { exact: true }).first().waitFor();
      assert.equal(await membership.getAttribute('data-project-id'), projectId);
      assert.equal(await membership.getAttribute('data-product-conversation-id'), receipt.product_conversation_id);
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
      assert.equal(shared.configured, sharedRoot);
      assert.equal(shared.kind, 'Shared directory');
      for (const root of [git, shared]) {
        assert.equal(posix.dirname(root.exposed), cwd, 'composed exposure is a child of the realized workspace');
        assert.notEqual(root.exposed, root.configured, 'exposure is distinct from its source folder');
      }
      assert.notEqual(git.exposed, shared.exposed, 'ordered roots have distinct exposures');
      assert.equal(new URL(page.url()).origin, origin.origin);
      return { route: new URL(page.url()).pathname, cwd, git, shared };
    }

    const before = await inspectPublishedMember();
    assert.notEqual(before.route, '/new', 'opened the ordinary published conversation');
    await page.reload();
    assert.deepEqual(await inspectPublishedMember(), before, 'reload reads the same member and realized workspace');
    return { projectId, requestId: receipt.request_id, productConversationId: receipt.product_conversation_id, ...before };
  } finally {
    await context.close();
  }
}
