import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { existsSync, renameSync, statSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';

export const finderQualification = process.env.PHOENIX_PROJECT_FINDER_QUALIFY === '1';
if (finderQualification) assert.equal(process.platform, 'darwin', 'Finder qualification requires macOS');

function isEndpoint(url, origin, pathname) {
  const candidate = new URL(url);
  return candidate.origin === origin && candidate.pathname === pathname;
}

function isReveal(request, origin) {
  return request.method() === 'POST' && isEndpoint(request.url(), origin, '/api/files/reveal');
}

async function openDetails(page) {
  const details = page.getByRole('button', { name: 'Details', exact: true });
  await details.waitFor({ state: 'visible', timeout: 15000 });
  if (await details.getAttribute('aria-expanded') !== 'true') await details.click();
  assert.equal(await details.getAttribute('aria-expanded'), 'true');
  return page.locator('#statebar-conversation-extension-details').getByRole('button', { name: 'Show in Finder', exact: true });
}

export async function witnessFinder(page, launch, expected, shape, { exclusions = false } = {}) {
  assert.ok(isAbsolute(expected));
  const origin = new URL(page.url()).origin;
  const lookup = new URL(`/api/product-conversations/creation/${encodeURIComponent(launch.request_id)}`, origin);
  const published = await page.request.get(lookup.href, { headers: { origin } });
  assert.equal(published.status(), 200, await published.text());
  const member = await published.json();
  assert.equal(member.kind, 'published');
  assert.equal(member.request_id, launch.request_id);
  assert.equal(member.product_conversation_id, launch.product_conversation_id);
  const memberUrl = new URL(member.canonical_route, page.url()).href;
  assert.equal(new URL(memberUrl).origin, origin);
  await page.waitForURL(memberUrl, { timeout: 15000 });
  const snapshot = await page.request.post('/api/conversation-reads/snapshot', {
    headers: { origin },
    data: { reference: member.transcript_row_id },
  });
  assert.equal(snapshot.status(), 200);
  const { conversation } = await snapshot.json();
  assert.equal(conversation.id, member.transcript_row_id);
  assert.equal(conversation.cwd, expected);
  assert.equal(conversation.worktree_path ?? expected, expected,
    'distinct worktree requires a separate independently verified fixture expectation');
  const button = await openDetails(page);
  await button.waitFor({ state: 'visible', timeout: 15000 });
  const before = statSync(expected);
  assert.ok(before.isDirectory());
  const [response] = await Promise.all([
    page.waitForResponse(r => isReveal(r.request(), origin), { timeout: 15000 }),
    button.click({ timeout: 15000 }),
  ]);
  assert.deepEqual(response.request().postDataJSON(), { path: expected });
  assert.equal(response.status(), 204);
  const after = statSync(expected);
  assert.ok(after.isDirectory());
  assert.deepEqual([after.dev, after.ino], [before.dev, before.ino]);
  // Fixture parents pipe stdout for their phase protocol and inherit stderr.
  console.error(JSON.stringify({ witness: 'finder-route-handoff', shape, memberUrl,
    cwd: conversation.cwd, worktreePath: conversation.worktree_path ?? null,
    requestedDirectory: expected, status: response.status() }));
  if (!exclusions) return;

  let revealPosts = 0;
  const recordReveal = request => { if (isReveal(request, origin)) revealPosts += 1; };
  const moved = `${expected}.finder-missing-${randomUUID()}`;
  renameSync(expected, moved);
  page.on('request', recordReveal);
  try {
    const [validation] = await Promise.all([
      page.waitForResponse(r => isEndpoint(r.url(), origin, '/api/validate-cwd')
        && new URL(r.url()).searchParams.get('path') === expected, { timeout: 15000 }),
      button.click({ timeout: 15000 }),
    ]);
    assert.equal(validation.status(), 200, await validation.text());
    assert.equal((await validation.json()).valid, false);
    await page.getByText('The workspace directory is no longer available.', { exact: true })
      .waitFor({ state: 'visible', timeout: 15000 });
    assert.equal(await button.count(), 0);
    assert.equal(revealPosts, 0);
  } finally {
    page.off('request', recordReveal);
    renameSync(moved, expected);
  }
  console.error(JSON.stringify({ witness: 'finder-missing-on-click', memberUrl, requestedDirectory: expected, revealPosts }));

  const remote = await page.context().newPage();
  try {
    const headers = { 'x-forwarded-for': '198.51.100.7' };
    await remote.setExtraHTTPHeaders(headers);
    let remoteRevealPosts = 0;
    remote.on('request', request => { if (isReveal(request, origin)) remoteRevealPosts += 1; });
    const [deployment, remoteButton] = await Promise.all([
      remote.waitForResponse(r => isEndpoint(r.url(), origin, '/api/deployment')
        && r.request().method() === 'GET', { timeout: 15000 }),
      (async () => {
        await remote.goto(memberUrl);
        return openDetails(remote);
      })(),
    ]);
    assert.equal(deployment.status(), 200);
    assert.equal((await deployment.json()).local_access, false);
    assert.equal(await remoteButton.count(), 0);

    // A missing parent keeps even a regressed locality check from launching Finder.
    const absentParent = join(expected, randomUUID());
    assert.ok(!existsSync(absentParent));
    const refusal = await remote.request.post(new URL('/api/files/reveal', memberUrl).href, {
      headers: { ...headers, origin },
      data: { path: join(absentParent, 'absent') },
    });
    assert.equal(refusal.status(), 403);
    assert.match(await refusal.text(), /reveal is available only to a browser running on the server host/);
    assert.equal(await remoteButton.count(), 0);
    assert.equal(remoteRevealPosts, 0);
    console.error(JSON.stringify({ witness: 'finder-forwarded-remote', memberUrl, localAccess: false, uiRevealPosts: remoteRevealPosts, directStatus: refusal.status() }));
  } finally {
    await remote.close();
  }
}
