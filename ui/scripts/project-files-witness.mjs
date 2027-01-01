import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';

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
  const rootResponse = response => /\/api\/managed-projects\/members\/[^/]+\/files$/.test(response.url());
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
      const observed = tab.waitForResponse(rootResponse);
      // Avoid leaving an unhandled rejection if the file controls never mount.
      void observed.catch(() => {});
      await tab.goto(url);
      const region = tab.getByRole('region', { name: 'Project files', exact: true });
      if (viewport.width < 1025) {
        await tab.getByRole('button', { name: 'Browse project files', exact: true }).filter({ visible: true }).first().click();
      } else {
        const expand = tab.getByRole('button', { name: 'Expand grounding panel', exact: true });
        await region.or(expand).filter({ visible: true }).first().waitFor({ state: 'visible' });
        if (await expand.isVisible()) await expand.click();
      }
      const response = await observed;
      assert.equal(response.status(), 200, await response.text());
      assert.equal(response.headers()['cache-control'], 'no-store');
      endpoint = new URL(response.url());
      const { kind, roots } = await response.json();
      assert.equal(kind, 'roots');
      assert.equal(roots.length, expected);
      assert.equal(new Set(roots.map(root => root.label)).size, expected);
      assert.ok(roots.every(root => !root.label.includes('/') && Object.keys(root).length === 2));
      await region.waitFor();
      for (const root of roots) {
        const content = root.ordinal < checkouts.length ? checkouts[root.ordinal] : shared;
        assert.ok(content);
        const summary = region.getByText(root.label, { exact: true });
        const directory = summary.locator('..');
        await summary.click();
        await directory.getByRole('button', { name: content.name, exact: true }).click();
        await region.getByText(content.text, { exact: true }).and(region.locator('pre')).waitFor();
        await region.getByRole('button', { name: 'Back to Project files' }).click();
        if (root.ordinal === 0) {
          const nested = directory.getByText(basename(proof), { exact: true });
          await nested.click();
          await nested.locator('..').getByRole('button', { name: 'note.txt', exact: true }).click();
          await region.getByText('nested browser text', { exact: true }).and(region.locator('pre')).waitFor();
          await region.getByRole('button', { name: 'Back to Project files' }).click();
          assert.equal(await region.getByText('outside-link', { exact: true }).count(), 0);
          assert.equal(await region.getByText('private-sentinel', { exact: true }).count(), 0);
        }
      }
      assert.equal(await region.getByText('.git', { exact: true }).count(), 0);
      const nestedName = basename(proof);
      const note = region.getByRole('button', { name: 'note.txt', exact: true });
      const preview = region.locator('pre').getByText('nested browser text', { exact: true });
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
        await region.getByText(roots[0].label, { exact: true }).waitFor();
        assert.equal(await region.count(), 1);
        assert.equal(await preview.count(), 0);
        await tab.setViewportSize(viewport);
        await region.waitFor({ state: 'detached' });
        await launch.waitFor();
        assert.equal(await overlay.count(), 0);
        assert.equal(await tab.evaluate(() => document.documentElement.dataset.projectFilesResize), 'same-document');
        await launch.click();
        await region.getByText(roots[0].label, { exact: true }).waitFor();
        assert.equal(await region.count(), 1);
        assert.equal(await preview.count(), 0);
        assert.equal(await back.count(), 0);
        assert.equal(await note.count(), 0);
        await region.getByText(roots[0].label, { exact: true }).click();
        await region.getByText(nestedName, { exact: true }).click();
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
        const response = await route.fetch({ headers: { ...route.request().headers(), 'x-forwarded-for': '192.0.2.1' } });
        await deliverDenial;
        await route.fulfill({ response });
      };
      await tab.route(deniedRead, forwardedRead);
      try {
        const observedRequest = tab.waitForRequest(request => deniedRead(new URL(request.url())));
        const observedDenial = tab.waitForResponse(response => deniedRead(new URL(response.url())));
        void observedRequest.catch(() => {});
        void observedDenial.catch(() => {});
        await region.getByText('pending', { exact: true }).click();
        await observedRequest;
        await note.click();
        await preview.waitFor({ state: 'visible' });
        await back.waitFor({ state: 'visible' });
        assert.equal(await note.count(), 0); // Hidden tree is out of the accessibility tree.
        assert.equal(await region.locator('summary').getByText(nestedName, { exact: true }).count(), 1);
        releaseDenial();
        assert.equal((await observedDenial).status(), 404);
        await region.getByText(/Project files unavailable/).waitFor();
        assert.equal(await region.locator('summary, button, pre').count(), 0);
        assert.deepEqual(genericReads, []);
      } finally {
        releaseDenial();
        await tab.unroute(deniedRead, forwardedRead);
        tab.off('request', observeGenericRead);
      }
      console.error(`Project browser witness: ${viewport.width < 1025 ? 'mobile' : 'desktop'} nested read, ${shared ? 'live shared read, ' : ''}denial clears cached tree and preview`);
    }
    assert.equal((await context.request.get(new URL('/api/files/list', endpoint).href, { params: { path: ordinaryPath } })).status(), 404);
    for (const [path, status] of [['../private-sentinel', 400], ['.git', 400], [`${basename(proof)}/outside-link/private-sentinel`, 404]]) {
      assert.equal((await context.request.get(endpoint.href, { params: { root: '0', path, text: 'true' } })).status(), status);
    }
    const wrongMember = endpoint.href.replace(/\/members\/[^/]+\/files$/, '/members/missing-member/files');
    assert.equal((await context.request.get(wrongMember)).status(), 404);
    for (const headers of [
      { forwarded: 'for=127.0.0.1' },
      { 'x-forwarded-for': '127.0.0.1, 192.0.2.1' },
      { 'x-forwarded-proto': 'https' },
      { 'x-forwarded-custom': 'value' },
      { 'x-real-ip': '127.0.0.1' },
    ]) {
      assert.equal((await context.request.get(endpoint.href, { headers })).status(), 404);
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
