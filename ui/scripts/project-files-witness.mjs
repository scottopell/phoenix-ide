import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';

const rootResponse = response => /\/api\/managed-projects\/members\/[^/]+\/files$/.test(response.url());
const summaryFor = (scope, label) => scope.locator('summary').and(scope.getByText(label, { exact: true }));
const previewFor = (region, text) => region.locator('pre').and(region.getByText(text, { exact: true }));

async function openProjectFiles(page, navigate, mobile) {
  const observed = page.waitForResponse(rootResponse);
  // Navigation or opening the controls can fail before we await the request.
  void observed.catch(() => {});
  await navigate();
  const region = page.getByRole('region', { name: 'Project files', exact: true });
  if (mobile) {
    await page.getByRole('button', { name: 'Browse project files', exact: true }).filter({ visible: true }).first().click();
  } else {
    const expand = page.getByRole('button', { name: 'Expand grounding panel', exact: true });
    await region.or(expand).filter({ visible: true }).first().waitFor({ state: 'visible' });
    if (await expand.isVisible()) await expand.click();
  }
  const response = await observed;
  assert.equal(response.status(), 200, await response.text());
  assert.equal(response.headers()['cache-control'], 'no-store');
  const { kind, roots } = await response.json();
  assert.equal(kind, 'roots');
  await region.waitFor();
  return { region, roots, endpoint: new URL(response.url()) };
}

export async function verifyRestartedProjectFiles(page, contents) {
  const { region, roots, endpoint } = await openProjectFiles(page, () => page.reload(), false);
  assert.deepEqual(roots.map(root => root.ordinal), contents.map((_, ordinal) => ordinal));
  for (const { ordinal, label } of roots) {
    const { name, text } = contents[ordinal];
    const summary = summaryFor(region, label);
    await summary.click();
    const observed = page.waitForResponse(response => {
      const url = new URL(response.url());
      return url.origin === endpoint.origin && url.pathname === endpoint.pathname
        && url.searchParams.get('root') === String(ordinal) && url.searchParams.get('path') === name
        && url.searchParams.get('text') === 'true';
    });
    void observed.catch(() => {});
    await summary.locator('..').getByRole('button', { name, exact: true }).click();
    const response = await observed;
    assert.equal(response.status(), 200, await response.text());
    assert.equal(response.headers()['cache-control'], 'no-store');
    assert.deepEqual(await response.json(), { kind: 'text', text });
    await previewFor(region, text).waitFor({ state: 'visible' });
    await region.getByRole('button', { name: 'Back to Project files', exact: true }).click();
  }
}

async function verifyMobileComposerIsolation(tab, launch) {
  const composer = tab.locator('#message-input');
  const focused = tab.locator(':focus');
  const dialog = tab.locator('dialog.project-file-browser-modal:modal');
  const close = dialog.getByRole('button', { name: 'Close', exact: true });
  const draft = 'unsent Project browser focus witness';
  const chat = url => /^\/api\/conversations\/[^/]+\/chat$/.test(url.pathname);
  let attemptedSends = 0;
  const guard = async route => {
    if (route.request().method() !== 'POST') return route.fallback();
    attemptedSends++;
    await route.abort();
  };
  await tab.route(chat, guard);
  try {
    await composer.fill(draft);
    await tab.getByRole('button', { name: 'Send message', exact: true }).and(tab.locator(':enabled')).waitFor();
    await launch.press('Enter');
    await close.and(focused).waitFor();
    await tab.keyboard.press('Shift+Tab');
    assert.ok(await dialog.evaluate(el => document.activeElement === document.body || el.contains(document.activeElement)),
      'reverse Tab must not focus background controls');
    // Start the shortcut from a neutral target so Enter cannot activate Close.
    await dialog.getByRole('region', { name: 'Project files', exact: true }).focus();
    await tab.keyboard.press('/');
    const focusStayedInDialog = await dialog.evaluate(el => el.contains(document.activeElement));
    await tab.keyboard.type(' must not reach composer');
    await tab.keyboard.press('Enter');
    assert.ok(focusStayedInDialog, 'slash must not focus the background composer');
    assert.equal(await composer.inputValue(), draft);
    assert.equal(attemptedSends, 0);
    await tab.keyboard.press('Escape');
    await dialog.waitFor({ state: 'detached' });
    await launch.and(focused).waitFor();
    await tab.keyboard.press('/');
    await composer.and(focused).waitFor();
    await tab.keyboard.press('End');
    await tab.keyboard.type(' restored');
    assert.equal(await composer.inputValue(), `${draft} restored`);
    await composer.fill('');
    assert.equal(attemptedSends, 0);
    console.error('Project browser witness: live composer isolated from reverse Tab, slash, typing and Enter; Escape restores launcher and slash restores composer');
  } finally {
    await tab.unroute(chat, guard);
  }
}

// Open the canonical member URL with the production desktop and mobile layouts.
export async function verifyProjectFiles(page, { checkouts, shared, ordinaryPath }) {
  const url = page.url();
  const context = page.context();
  const tab = await context.newPage();
  tab.setDefaultTimeout(30000);
  await tab.addInitScript(() => {
    if (innerWidth >= 1025 && !sessionStorage.getItem('project-files-collapse-seeded')) {
      localStorage.setItem('file-explorer-width-collapsed', 'true');
      sessionStorage.setItem('project-files-collapse-seeded', 'true');
    }
  });
  const expected = checkouts.length + Number(!!shared);
  let endpoint;
  let proof;
  let privateDir;
  try {
    // These are disposable, real filesystem fixtures, written after publication.
    proof = mkdtempSync(join(checkouts[0].path, 'explorer-proof-'));
    privateDir = mkdtempSync(join(dirname(checkouts[0].path), 'private-proof-'));
    writeFileSync(join(proof, 'note.txt'), 'nested browser text');
    mkdirSync(join(proof, 'pending'));
    writeFileSync(join(privateDir, 'private-sentinel'), 'private browser text');
    symlinkSync(privateDir, join(proof, 'outside-link'));
    for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
      await tab.setViewportSize(viewport);
      const opened = await openProjectFiles(tab, () => tab.goto(url), viewport.width < 1025);
      const { region, roots } = opened;
      endpoint = opened.endpoint;
      assert.equal(roots.length, expected);
      assert.equal(new Set(roots.map(root => root.label)).size, expected);
      assert.ok(roots.every(root => !root.label.includes('/') && Object.keys(root).length === 2));
      for (const root of roots) {
        const content = root.ordinal < checkouts.length ? checkouts[root.ordinal] : shared;
        assert.ok(content);
        const summary = summaryFor(region, root.label);
        const directory = summary.locator('..');
        await summary.click();
        await directory.getByRole('button', { name: content.name, exact: true }).click();
        await previewFor(region, content.text).waitFor();
        await region.getByRole('button', { name: 'Back to Project files' }).click();
        if (root.ordinal === 0) {
          const nested = summaryFor(directory, basename(proof));
          await nested.click();
          await nested.locator('..').getByRole('button', { name: 'note.txt', exact: true }).click();
          await previewFor(region, 'nested browser text').waitFor();
          await region.getByRole('button', { name: 'Back to Project files' }).click();
          assert.equal(await region.getByText('outside-link', { exact: true }).count(), 0);
          assert.equal(await region.getByText('private-sentinel', { exact: true }).count(), 0);
        }
      }
      assert.equal(await region.getByText('.git', { exact: true }).count(), 0);
      const nestedName = basename(proof);
      const note = region.getByRole('button', { name: 'note.txt', exact: true });
      const preview = previewFor(region, 'nested browser text');
      const back = region.getByRole('button', { name: 'Back to Project files' });
      if (viewport.width < 1025) {
        const launch = tab.getByRole('button', { name: 'Browse project files', exact: true }).filter({ visible: true }).first();
        const overlay = tab.locator('.file-browser-overlay');
        const expand = tab.getByRole('button', { name: 'Expand grounding panel', exact: true });
        // This token belongs to the document, not storage: a reload loses it.
        await tab.evaluate(() => { document.documentElement.dataset.projectFilesResize = 'same-document'; });
        await note.click();
        await preview.waitFor({ state: 'visible' });
        await tab.setViewportSize({ width: 1440, height: 1000 });
        await overlay.waitFor({ state: 'detached' });
        await region.or(expand).filter({ visible: true }).first().waitFor();
        if (await expand.isVisible()) await expand.click();
        await summaryFor(region, roots[0].label).waitFor();
        assert.equal(await region.count(), 1);
        assert.equal(await preview.count(), 0);
        await tab.setViewportSize(viewport);
        await region.waitFor({ state: 'detached' });
        await launch.waitFor();
        assert.equal(await overlay.count(), 0);
        assert.equal(await tab.evaluate(() => document.documentElement.dataset.projectFilesResize), 'same-document');
        await verifyMobileComposerIsolation(tab, launch);
        await launch.press('Enter');
        await overlay.getByRole('button', { name: 'Close', exact: true }).and(tab.locator(':focus')).waitFor();
        await summaryFor(region, roots[0].label).waitFor();
        assert.equal(await region.count(), 1);
        assert.equal(await preview.count(), 0);
        assert.equal(await back.count(), 0);
        assert.equal(await note.count(), 0);
        await summaryFor(region, roots[0].label).click();
        await summaryFor(region, nestedName).click();
        console.error('Project browser witness: same-document mobile→desktop→mobile opens a fresh session');
      }
      // Obtain a real denial while keeping its delivery independent of the
      // authorized file preview. Release the response only once text is visible.
      const deniedRead = url => url.origin === endpoint.origin && url.pathname === endpoint.pathname
        && url.searchParams.get('path') === `${nestedName}/pending` && !url.searchParams.has('text');
      const genericReads = [];
      const observeGenericRead = request => {
        if (new URL(request.url()).pathname.startsWith('/api/files/')) genericReads.push(request.url());
      };
      tab.on('request', observeGenericRead);
      let releaseDenial;
      const deliverDenial = new Promise(resolve => { releaseDenial = resolve; });
      const forwardedRead = async route => {
        const response = await context.request.get(route.request().url(), {
          headers: { origin: endpoint.origin, 'x-forwarded-for': '192.0.2.1' },
        });
        await deliverDenial;
        await route.fulfill({ response });
      };
      await tab.route(deniedRead, forwardedRead);
      try {
        const observedRequest = tab.waitForRequest(request => deniedRead(new URL(request.url())));
        const observedDenial = tab.waitForResponse(response => deniedRead(new URL(response.url())));
        void observedRequest.catch(() => {});
        void observedDenial.catch(() => {});
        await summaryFor(region, 'pending').click();
        await observedRequest;
        await note.focus();
        await note.press('Enter');
        await preview.waitFor({ state: 'visible' });
        await back.and(tab.locator(':focus')).waitFor();
        assert.equal(await note.count(), 0); // Hidden tree is out of the accessibility tree.
        assert.equal(await summaryFor(region, nestedName).count(), 1);
        releaseDenial();
        assert.equal((await observedDenial).status(), 404);
        await region.getByText(/Project files unavailable/).waitFor();
        assert.equal(await region.locator('summary, button, pre').count(), 0);
        assert.deepEqual(genericReads, []);
        await region.and(tab.locator(':focus')).waitFor();
        if (viewport.width < 1025) {
          await region.press('Escape');
          await tab.locator('.file-browser-overlay').waitFor({ state: 'detached' });
          await tab.getByRole('button', { name: 'Browse project files', exact: true }).and(tab.locator(':focus')).waitFor();
        }
      } finally {
        releaseDenial();
        await tab.unroute(deniedRead, forwardedRead);
        tab.off('request', observeGenericRead);
      }
      console.error(`Project browser witness: ${viewport.width < 1025 ? 'mobile' : 'desktop'} nested read, ${shared ? 'live shared read, ' : ''}denial clears cached tree and preview`);
    }
    const ownerRead = (url, { headers, ...options } = {}) => context.request.get(url, {
      ...options, headers: { origin: endpoint.origin, ...headers },
    });
    assert.equal((await ownerRead(new URL('/api/files/list', endpoint).href, { params: { path: ordinaryPath } })).status(), 404);
    for (const [path, status] of [['../private-sentinel', 400], ['.git', 400], [`${basename(proof)}/outside-link/private-sentinel`, 404]]) {
      assert.equal((await ownerRead(endpoint.href, { params: { root: '0', path, text: 'true' } })).status(), status);
    }
    const wrongMember = endpoint.href.replace(/\/members\/[^/]+\/files$/, '/members/missing-member/files');
    assert.equal((await ownerRead(wrongMember)).status(), 404);
    for (const headers of [
      { forwarded: 'for=127.0.0.1' },
      { 'x-forwarded-for': '127.0.0.1, 192.0.2.1' },
      { 'x-forwarded-proto': 'https' },
      { 'x-forwarded-custom': 'value' },
      { 'x-real-ip': '127.0.0.1' },
    ]) {
      assert.equal((await ownerRead(endpoint.href, { headers })).status(), 404);
    }
    const guest = await context.browser().newContext();
    try {
      assert.ok([401, 403].includes((await guest.request.get(endpoint.href)).status()));
    } finally { await guest.close(); }
    return endpoint.href;
  } finally {
    await tab.close();
    if (proof) rmSync(proof, { recursive: true, force: true });
    if (privateDir) rmSync(privateDir, { recursive: true, force: true });
  }
}
