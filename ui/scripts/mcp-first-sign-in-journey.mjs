// Synthetic real-browser native loopback OAuth journey: verifies the shared
// Desktop loopback listener (`callbackUrl`) -> canonical Phoenix origin ->
// owner-admitted sign-in receipt -> `ember_grant` inspection and replacement
// lineage behavior plus a separate Gmail Desktop replacement against loopback.
import assert from 'node:assert/strict';
import { readFileSync, readlinkSync } from 'node:fs';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { chromium } from 'playwright';

const UUID_PATTERN = '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}';
const RECEIPT_HREF_RE = new RegExp(`^/api/mcp/oauth/receipt/(${UUID_PATTERN})$`);
const SAVED_GRANT_RE = new RegExp(`^Saved OAuth grant ID: (${UUID_PATTERN})$`, 'm');

function requireDesktopIsolation() {
  assert.equal(process.platform, 'linux');
  assert.equal(process.ppid, 1, 'Desktop browser must be launched by the isolated Rust fixture');
  const outerNet = process.env.PHOENIX_MCP_PARENT_NETNS;
  assert.match(outerNet ?? '', /^net:\[\d+\]$/);
  const currentNet = readlinkSync('/proc/self/ns/net');
  assert.equal(currentNet, readlinkSync('/proc/1/ns/net'));
  assert.notEqual(currentNet, outerNet);
  const interfaces = readFileSync('/proc/net/dev', 'utf8').trimEnd().split('\n').slice(2);
  assert.deepEqual(interfaces.map(line => line.split(':')[0].trim()), ['lo']);
  for (const variable of ['BASE', 'CALLBACK', 'PROVIDER']) {
    const url = new URL(process.env[`PHOENIX_MCP_FIXTURE_${variable}`]);
    assert.equal(url.protocol, 'http:');
    assert.equal(url.hostname, '127.0.0.1');
    assert.ok(url.port && !url.username && !url.password);
  }
}

async function qualifyDesktopManagement(browser, baseURL, password) {
  const context = await browser.newContext({ baseURL, serviceWorkers: 'block' });
  context.setDefaultTimeout(10000);
  const origin = new URL(baseURL).origin;
  const callback = new URL(process.env.PHOENIX_MCP_FIXTURE_CALLBACK);
  const consent = 'https://accounts.google.com/o/oauth2/v2/auth';
  const scopes = [
    'gmail.messages.readonly', 'gmail.labels.readonly', 'gmail.messages.modify',
    'gmail.settings.filters.readonly',
  ].map(scope => `https://www.googleapis.com/auth/${scope}`).sort();
  let code = 'fixture-desktop-rejected';
  let denied = false;
  let lastState;
  let consents = 0;
  await context.route('**/*', async route => {
    const url = new URL(route.request().url());
    if (url.origin === origin || url.href.split('?')[0] === callback.href) {
      await route.continue();
    } else if (url.href.split('?')[0] === consent) {
      // Fulfill in Chromium; the provider URL is never sent over the network.
      assert.equal(url.searchParams.get('redirect_uri'), callback.href);
      assert.equal(url.searchParams.get('client_id'), 'synthetic-public-client');
      assert.equal(url.searchParams.get('code_challenge_method'), 'S256');
      assert.ok(url.searchParams.get('code_challenge'));
      assert.deepEqual(url.searchParams.get('scope').split(' ').sort(), scopes);
      const redirect = new URL(callback);
      lastState = url.searchParams.get('state');
      assert.ok(lastState);
      redirect.searchParams.set('state', lastState);
      if (denied) redirect.searchParams.set('error', 'access_denied');
      else redirect.searchParams.set('code', code);
      consents += 1;
      await route.fulfill({ status: 302, headers: { location: redirect.href } });
    } else {
      await route.abort();
    }
  });
  const headers = { origin };
  const login = await context.request.post('/api/auth/login', { headers, data: { password } });
  assert.equal(login.status(), 200);
  const inspect = async () => {
    const response = await context.request.get('/api/mcp/status?ember_grant=gmail-desktop', { headers });
    assert.equal(response.status(), 200);
    assert.equal(response.headers()['cache-control'], 'no-store');
    const projection = await response.json();
    assert.ok(!JSON.stringify(projection).includes('fixture-desktop-'));
    return projection;
  };
  const original = await inspect();
  assert.equal(original.status, 'review_required');
  assert.match(original.grant_id, new RegExp(`^${UUID_PATTERN}$`));

  const page = await context.newPage();
  await page.goto('/settings/mcp');
  await page.getByRole('heading', { name: 'MCP connections' }).waitFor();
  const signIn = page.getByRole('button', { name: 'Sign in again to gmail-desktop' });
  const confirmation = page.getByRole('group', { name: 'Prepare sign-in for gmail-desktop' });
  phase = 'Desktop cancel before preparing';
  await signIn.click();
  await confirmation.getByText(/additional Gmail permissions/i).waitFor();
  await confirmation.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.deepEqual(await inspect(), original);
  assert.equal(consents, 0);

  phase = 'Desktop stale predecessor is refused before consent';
  const stale = await context.request.post('/api/mcp/servers/gmail-desktop/reauthorize', {
    headers, data: { replace_predecessor: '00000000-0000-4000-8000-000000000000', gmail_management: true },
  });
  assert.equal(stale.status(), 409);
  assert.equal(stale.headers()['cache-control'], 'no-store');
  assert.deepEqual(await inspect(), original);
  assert.equal(consents, 0);

  const replace = async title => {
    await signIn.click();
    const [prepared] = await Promise.all([
      page.waitForResponse(response => response.url() === `${origin}/api/mcp/servers/gmail-desktop/reauthorize`
        && response.request().method() === 'POST'),
      confirmation.getByRole('button', { name: 'Prepare replacement link' }).click(),
    ]);
    assert.equal(prepared.status(), 200);
    assert.equal(prepared.headers()['cache-control'], 'no-store');
    assert.deepEqual(prepared.request().postDataJSON(), {
      replace_predecessor: original.grant_id, gmail_management: true,
    });
    const link = page.getByRole('link', { name: /^Continue to .* for gmail-desktop/ });
    const [popup] = await Promise.all([page.waitForEvent('popup'), link.click()]);
    await popup.getByRole('heading', { name: title, exact: true }).waitFor();
    return popup;
  };
  phase = 'Desktop provider cancellation preserves predecessor';
  denied = true;
  const canceled = await replace('Authorization failed');
  await canceled.getByText(/provider denied sign-in/i).waitFor();
  await canceled.close();
  assert.deepEqual(await inspect(), original);
  const canceledState = lastState;
  denied = false;
  await page.reload();

  phase = 'Desktop exchange failure preserves predecessor';
  await (await replace('Authorization failed')).close();
  assert.deepEqual(await inspect(), original);
  await page.reload();
  phase = 'Desktop replacement yields dormant reviewed receipt';
  code = 'fixture-desktop-code';
  const popup = await replace('Gmail permissions saved');
  const receiptLink = await popup.locator('a[href^="/api/mcp/oauth/receipt/"]').getAttribute('href');
  assert.match(receiptLink, RECEIPT_HREF_RE);
  const receipt = await context.newPage();
  await receipt.goto(receiptLink);
  const saved = (await receipt.locator('body').innerText()).match(SAVED_GRANT_RE)?.[1];
  await receipt.close();
  assert.ok(saved && saved !== original.grant_id);
  phase = 'Desktop canceled callback cannot overwrite the replacement';
  const replay = new URL('/api/mcp/oauth/callback', origin);
  replay.searchParams.set('state', canceledState);
  replay.searchParams.set('code', 'fixture-desktop-code');
  const replayPage = await context.newPage();
  assert.equal((await replayPage.goto(replay.href)).status(), 400);
  await replayPage.getByRole('heading', { name: 'Authorization failed', exact: true }).waitFor();
  await replayPage.close();
  assert.deepEqual(await inspect(), { status: 'review_required', grant_id: saved });
  await popup.close();
  await page.reload();
  await page.getByText('gmail-desktop', { exact: true }).first().waitFor();
  assert.equal(await signIn.count(), 0);
  assert.equal(await page.getByRole('link', { name: /^Sign in to gmail-desktop/ }).count(), 0);
  const response = await context.request.get('/api/mcp/status', { headers });
  assert.equal(response.status(), 200);
  const [slot] = await response.json();
  assert.equal(slot.name, 'gmail-desktop');
  assert.equal(slot.state, 'dormant');
  assert.deepEqual(slot.saved_desktop_grant, { kind: 'management', grant_id: saved });
  assert.equal(slot.ready_reauthorization_attempt_id, undefined);
  assert.equal(slot.tool_count, 0);
  assert.equal(slot.pending_oauth_url, null);
  assert.equal(consents, 3);
  await context.close();
}

async function qualifyDesktopRemoval(browser, baseURL, password) {
  const context = await browser.newContext({ baseURL, serviceWorkers: 'block' });
  context.setDefaultTimeout(10000);
  const origin = new URL(baseURL).origin;
  const headers = { origin };
  await context.route('**/*', route => new URL(route.request().url()).origin === origin
    ? route.continue() : route.abort());
  const login = await context.request.post('/api/auth/login', { headers, data: { password } });
  assert.equal(login.status(), 200);
  const apiPath = '/api/mcp/servers/gmail-desktop/saved-desktop-grant/management/';
  const status = await context.request.get('/api/mcp/status', { headers });
  assert.equal(status.status(), 200);
  assert.equal(status.headers()['cache-control'], 'no-store');
  const [slot] = await status.json();
  assert.equal(slot.name, 'gmail-desktop');
  assert.equal(slot.state, 'dormant');
  assert.equal(slot.tool_count, 0);
  assert.equal(slot.pending_oauth_url, null);
  assert.equal(slot.saved_desktop_grant.kind, 'management');
  assert.match(slot.saved_desktop_grant.grant_id, new RegExp(`^${UUID_PATTERN}$`));

  phase = 'Desktop removal rejects stale and forwarded requests';
  assert.equal((await context.request.delete(`${apiPath}00000000-0000-4000-8000-000000000000`, { headers })).status(), 409);
  const exactPath = `${apiPath}${slot.saved_desktop_grant.grant_id}`;
  const forwarded = { ...headers, 'x-real-ip': '127.0.0.1' };
  assert.equal((await context.request.delete(exactPath, { headers: forwarded })).status(), 403);
  assert.deepEqual(await (await context.request.get('/api/mcp/status', { headers: forwarded })).json(), []);

  const page = await context.newPage();
  await page.goto('/settings/mcp');
  await page.getByText('Saved Gmail management login · not serving').waitFor();
  const remove = page.getByRole('button', { name: 'Remove saved Gmail management login for gmail-desktop' });
  phase = 'Desktop removal requires owner confirmation, even when unconfigured';
  page.once('dialog', dialog => dialog.dismiss());
  await remove.click();
  assert.equal((await (await context.request.get('/api/mcp/status', { headers })).json())[0].saved_desktop_grant.grant_id,
    slot.saved_desktop_grant.grant_id);
  page.once('dialog', dialog => dialog.accept());
  const [deleted] = await Promise.all([
    page.waitForResponse(response => response.url() === `${origin}${exactPath}` && response.request().method() === 'DELETE'),
    remove.click(),
  ]);
  assert.equal(deleted.status(), 204);
  await remove.waitFor({ state: 'detached' });
  assert.deepEqual(await (await context.request.get('/api/mcp/status', { headers })).json(), []);
  await context.close();
}

async function qualifyDesktopLegacyRecovery(browser, baseURL, password) {
  const context = await browser.newContext({ baseURL, serviceWorkers: 'block' });
  context.setDefaultTimeout(10000);
  const origin = new URL(baseURL).origin;
  const headers = { origin };
  const callback = new URL(process.env.PHOENIX_MCP_FIXTURE_CALLBACK);
  const scopes = ['gmail.messages.readonly', 'gmail.labels.readonly']
    .map(scope => `https://www.googleapis.com/auth/${scope}`).sort();
  let consents = 0;
  await context.route('**/*', async route => {
    const url = new URL(route.request().url());
    if (url.origin === origin || url.href.split('?')[0] === callback.href) {
      await route.continue();
    } else if (url.href.split('?')[0] === 'https://accounts.google.com/o/oauth2/v2/auth') {
      assert.equal(url.searchParams.get('redirect_uri'), callback.href);
      assert.equal(url.searchParams.get('client_id'), 'synthetic-public-client');
      assert.equal(url.searchParams.get('code_challenge_method'), 'S256');
      assert.ok(url.searchParams.get('code_challenge'));
      assert.deepEqual(url.searchParams.get('scope').split(' ').sort(), scopes);
      const state = url.searchParams.get('state');
      assert.ok(state);
      const redirect = new URL(callback);
      redirect.searchParams.set('state', state);
      redirect.searchParams.set('code', 'fixture-desktop-read-only-code');
      consents++;
      await route.fulfill({ status: 302, headers: { location: redirect.href } });
    } else {
      await route.abort();
    }
  });
  assert.equal((await context.request.post('/api/auth/login', { headers, data: { password } })).status(), 200);
  const inspect = async () => {
    const response = await context.request.get('/api/mcp/status', { headers });
    assert.equal(response.status(), 200);
    assert.equal(response.headers()['cache-control'], 'no-store');
    const [server] = await response.json();
    assert.equal(server.name, 'gmail-desktop');
    return server;
  };
  const provider = new URL(process.env.PHOENIX_MCP_FIXTURE_PROVIDER);
  const traffic = async () => {
    const response = await context.request.get(new URL('/fixture/traffic', provider).href);
    assert.equal(response.status(), 200);
    return response.json();
  };
  const before = await traffic();
  const blocked = await inspect();
  assert.notEqual(blocked.state, 'ready');
  assert.equal(blocked.enabled, false);
  assert.deepEqual(blocked.tools, []);
  assert.equal(blocked.pending_oauth_url, null);
  assert.equal(blocked.saved_desktop_grant.kind, 'blocked_legacy');
  const id = blocked.saved_desktop_grant.grant_id;
  assert.match(id, new RegExp(`^${UUID_PATTERN}$`));
  const stem = '/api/mcp/servers/gmail-desktop/saved-desktop-grant';
  for (const path of [`${stem}/management/${id}`, `${stem}/blocked_legacy/00000000-0000-4000-8000-000000000000`]) {
    assert.equal((await context.request.delete(path, { headers })).status(), 409);
  }
  const forwarded = { ...headers, 'x-real-ip': '127.0.0.1' };
  const forwardedStatus = await context.request.get('/api/mcp/status', { headers: forwarded });
  assert.equal(forwardedStatus.status(), 200);
  assert.ok((await forwardedStatus.json()).every(server => server.saved_desktop_grant === undefined));
  assert.equal((await context.request.delete(`${stem}/blocked_legacy/${id}`, { headers: forwarded })).status(), 403);
  const page = await context.newPage();
  await page.goto('/settings/mcp');
  await page.getByText('Blocked legacy Gmail login · not serving', { exact: true }).waitFor();
  const signIn = page.getByRole('link', { name: /^Sign in to gmail-desktop/ });
  assert.equal(await signIn.count(), 0);
  const remove = page.getByRole('button', { name: 'Remove blocked legacy Gmail login for gmail-desktop' });
  await remove.waitFor();
  page.once('dialog', async dialog => {
    assert.match(dialog.message(), /does not revoke access at Google/);
    await dialog.accept();
  });
  const [deleted] = await Promise.all([
    page.waitForResponse(response => response.url() === `${origin}${stem}/blocked_legacy/${id}`
      && response.request().method() === 'DELETE'),
    remove.click(),
  ]);
  assert.equal(deleted.status(), 204);
  await remove.waitFor({ state: 'detached' });
  const removed = await inspect();
  assert.equal(removed.saved_desktop_grant, undefined);
  assert.equal(removed.enabled, false);
  assert.equal(removed.pending_oauth_url, null);
  assert.equal(consents, 0);
  assert.deepEqual(await traffic(), before);

  phase = 'legacy recovery enables fresh read-only sign-in';
  const enable = await context.request.post('/api/mcp/servers/gmail-desktop/enable', { headers });
  assert.ok(enable.ok());
  await page.getByRole('button', { name: 'Reload configuration' }).click();
  const [popup] = await Promise.all([page.waitForEvent('popup'), signIn.click()]);
  await popup.getByRole('heading', { name: 'Authorization complete' }).waitFor();
  assert.equal(new URL(popup.url()).origin, origin);
  assert.equal(consents, 1);
  const [, tokensAfter, deletesAfter] = await traffic();
  assert.equal(tokensAfter, before[1] + 1);
  assert.equal(deletesAfter, before[2]);
  assert.equal((await context.request.delete(`${stem}/blocked_legacy/${id}`, { headers })).status(), 409);
  await context.close();
}

async function qualifyPublicClient(browser, baseURL, password) {

  const callbackUrl = new URL(process.env.PHOENIX_MCP_FIXTURE_CALLBACK);
  const providerOrigin = new URL(process.env.PHOENIX_MCP_FIXTURE_PROVIDER).origin;
  const fixtureOrigin = new URL(baseURL).origin;
  assert.notEqual(providerOrigin, callbackUrl.origin);
  assert.notEqual(callbackUrl.origin, fixtureOrigin);
  assert.notEqual(providerOrigin, fixtureOrigin);
  const fixturePath = (url, path) => url.origin === fixtureOrigin && url.pathname === path;
  const assertNoPrivateText = text => {
    assert.ok(!/fixture-private|fixture-code|client_secret is missing\.|initial-access|initial-refresh|rotated-access|rotated-refresh|renewed-access|renewed-refresh|replacement-access|replacement-refresh/.test(text));
    assert.ok(!text.includes(password));
  };

  const context = await browser.newContext({ baseURL });
  context.setDefaultTimeout(10000);
  const headers = { origin: baseURL };
  phase = 'owner login';
  const login = await context.request.post('/api/auth/login', {
    headers,
    data: { password },
  });
  assert.equal(login.status(), 200);
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  phase = 'MCP connections';
  await page.clock.install();
  await page.goto('/settings/mcp');
  await page.getByRole('heading', { name: 'MCP connections' }).waitFor();
  await page.getByText(/browser on the computer running Phoenix/).waitFor();
  const signIn = page.getByRole('link', { name: /^Sign in to public-catalog/ });
  const readStatus = async response => {
    assert.equal(response.status(), 200);
    const servers = await response.json();
    assert.equal(servers.length, 1);
    return servers[0];
  };
  const loadStatus = async () => readStatus(await context.request.get('/api/mcp/status', { headers, timeout: 10000 }));
  const inspectPath = '/api/mcp/status?ember_grant=public-catalog';
  const inspectGrant = async () => {
    const response = await context.request.get(inspectPath, { headers, timeout: 10000 });
    assert.equal(response.status(), 200);
    assert.equal(response.headers()['cache-control'], 'no-store');
    return response.json();
  };
  const checkPending = async () => {
    await signIn.waitFor();
    const slot = await loadStatus();
    assert.equal(slot.state, 'unauthorized');
    assert.equal(slot.tool_count, 0);
    assert.ok(typeof slot.pending_oauth_url === 'string' && slot.pending_oauth_url.length > 0);
    const flow = new URL(slot.pending_oauth_url);
    assert.equal(flow.origin, providerOrigin);
    assert.equal(flow.searchParams.get('redirect_uri'), callbackUrl.href);
    return flow;
  };
  const initialFlow = await checkPending();
  const invoke = async () => (await context.request.post('/api/test/mcp/invoke', {
    headers, timeout: 10000,
  })).status();
  phase = 'pre-auth invocation and inspection';
  assert.equal(await invoke(), 409);
  assert.deepEqual(await inspectGrant(), {
    status: 'not_eligible',
    reason: 'native_oauth_grant_unavailable',
  });

  async function checkReceiptAdmissionGates(receiptPath) {
    phase = 'receipt unauthenticated browser gate';
    const unauthenticated = await browser.newContext({ baseURL });
    unauthenticated.setDefaultTimeout(10000);
    try {
      const anonTab = await unauthenticated.newPage();
      const denied = await anonTab.goto(receiptPath);
      assert.ok(denied);
      assert.equal(denied.status(), 401);
      assert.equal(denied.headers()['cache-control'], 'no-store');
      assert.equal(denied.headers()['referrer-policy'], 'no-referrer');
      assert.ok(!(await anonTab.locator('body').innerText()).includes('Saved OAuth grant ID'));
      const anonInspect = await unauthenticated.request.get(inspectPath, { timeout: 10000 });
      assert.equal(anonInspect.status(), 401);
      assert.equal(anonInspect.headers()['cache-control'], 'no-store');
      assert.ok(!(await anonInspect.text()).includes('grant_id'));
    } finally {
      await unauthenticated.close();
    }

    phase = 'receipt non-canonical origin browser gate';
    const crossOriginTab = await context.newPage();
    try {
      const metadata = await crossOriginTab.goto(`${providerOrigin}/.well-known/oauth-authorization-server`);
      assert.ok(metadata && metadata.status() === 200);
      const target = `${fixtureOrigin}${receiptPath}`;
      const [denied] = await Promise.all([
        crossOriginTab.waitForResponse(res => res.url() === target),
        crossOriginTab.waitForURL(target, { timeout: 10000 }),
        crossOriginTab.evaluate(href => {
          const anchor = document.createElement('a');
          anchor.href = href;
          document.body.appendChild(anchor);
          anchor.click();
        }, target),
      ]);
      assert.equal(denied.status(), 403);
      assert.equal(denied.headers()['cache-control'], 'no-store');
      assert.equal(denied.headers()['referrer-policy'], 'no-referrer');
      assert.ok(!(await crossOriginTab.locator('body').innerText()).includes('Saved OAuth grant ID'));
    } finally {
      await crossOriginTab.close();
    }

    phase = 'receipt and inspection direct-local gates';
    const forwardedReceipt = await context.request.get(receiptPath, {
      headers: { ...headers, 'x-forwarded-for': '127.0.0.1' },
      timeout: 10000,
    });
    assert.equal(forwardedReceipt.status(), 403);
    assert.equal(forwardedReceipt.headers()['cache-control'], 'no-store');
    assert.equal(forwardedReceipt.headers()['referrer-policy'], 'no-referrer');
    assert.ok(!(await forwardedReceipt.text()).includes('Saved OAuth grant ID'));
    for (const badHeaders of [
      { origin: providerOrigin },
      { ...headers, 'x-forwarded-for': '127.0.0.1' },
    ]) {
      const deniedInspect = await context.request.get(inspectPath, {
        headers: badHeaders,
        timeout: 10000,
      });
      assert.equal(deniedInspect.status(), 403);
      assert.equal(deniedInspect.headers()['cache-control'], 'no-store');
      assert.ok(!(await deniedInspect.text()).includes('grant_id'));
    }
  }

  async function callback(title, diagnostic, link = signIn, reSignIn = false, { keepOpen = false } = {}) {
    const hops = [];
    const onResponse = response => {
      const url = new URL(response.url());
      if ((url.origin === providerOrigin && url.pathname === '/authorize')
        || (url.origin === callbackUrl.origin && url.pathname === callbackUrl.pathname)
        || fixturePath(url, '/api/mcp/oauth/callback')) {
        hops.push({
          origin: url.origin,
          pathname: url.pathname,
          status: response.status(),
          headers: response.headers(),
        });
      }
    };
    context.on('response', onResponse);
    let tab;
    try {
      [tab] = await Promise.all([context.waitForEvent('page', { timeout: 10000 }), link.click()]);
      if (reSignIn) phase = 're-sign-in callback navigation';
      await tab.waitForURL(url => fixturePath(url, '/api/mcp/oauth/callback'), { timeout: 10000 });
    } finally {
      context.off('response', onResponse);
    }
    assert.equal(hops.length, 3);
    assert.equal(hops[0].origin, providerOrigin);
    assert.equal(hops[0].pathname, '/authorize');
    assert.equal(hops[0].status, 303);
    const bounceTarget = new URL(hops[0].headers.location, providerOrigin);
    assert.equal(bounceTarget.origin, callbackUrl.origin);
    assert.equal(bounceTarget.pathname, callbackUrl.pathname);
    assert.equal(hops[1].origin, callbackUrl.origin);
    assert.equal(hops[1].pathname, callbackUrl.pathname);
    assert.equal(hops[1].status, 302);
    const canonicalTarget = new URL(hops[1].headers.location, callbackUrl.origin);
    assert.equal(canonicalTarget.origin, fixtureOrigin);
    assert.equal(canonicalTarget.pathname, '/api/mcp/oauth/callback');
    assert.equal(hops[2].origin, fixtureOrigin);
    assert.equal(hops[2].pathname, '/api/mcp/oauth/callback');
    assert.equal(hops[2].status, diagnostic ? 400 : 200);
    assert.equal(hops[2].headers['cache-control'], 'no-store');
    assert.equal(hops[2].headers['referrer-policy'], 'no-referrer');
    const landedUrl = new URL(tab.url());
    assert.equal(landedUrl.origin, fixtureOrigin);
    assert.deepEqual([...landedUrl.searchParams.keys()].sort(), ['code', 'iss', 'state']);

    if (reSignIn) {
      phase = 're-sign-in callback result';
      if (await tab.getByRole('heading', { name: 'Authorization failed', exact: true }).isVisible()) {
        phase = 're-sign-in callback rejected';
      } else if (await tab.getByRole('heading', { name: 'Authorization saved; connection not ready', exact: true }).isVisible()) {
        phase = 're-sign-in grant saved without ready connection';
      }
    }
    await tab.getByRole('heading', { name: title, exact: true }).waitFor({ timeout: 10000 });
    if (diagnostic) {
      await tab.getByText(diagnostic).waitFor();
    }
    const content = await tab.locator('body').innerText();
    assertNoPrivateText(content);
    assert.ok(!content.includes('Saved OAuth grant ID'));
    const receiptLink = tab.getByRole('link', { name: "Review this sign-in's saved grant", exact: true });
    if (diagnostic) {
      assert.equal(await receiptLink.count(), 0);
      await tab.close();
      return null;
    }

    await receiptLink.waitFor();
    const receiptPath = await receiptLink.getAttribute('href');
    const hrefMatch = RECEIPT_HREF_RE.exec(receiptPath ?? '');
    assert.ok(hrefMatch);
    const selector = hrefMatch[1];
    if (!reSignIn) {
      await checkReceiptAdmissionGates(receiptPath);
      phase = 'admitted owner sign-in receipt';
    } else {
      phase = 're-sign-in admitted owner receipt';
    }
    const completedCallbackUrl = tab.url();
    const receiptTarget = `${fixtureOrigin}${receiptPath}`;
    const [receiptResponse] = await Promise.all([
      tab.waitForResponse(res => res.url() === receiptTarget),
      tab.waitForURL(receiptTarget, { timeout: 10000 }),
      receiptLink.click(),
    ]);
    assert.equal(receiptResponse.status(), 200);
    assert.equal(receiptResponse.headers()['cache-control'], 'no-store');
    assert.equal(receiptResponse.headers()['referrer-policy'], 'no-referrer');
    assert.equal(receiptResponse.request().headers()['referer'], undefined);
    await tab.getByRole('heading', { name: 'Sign-in receipt', exact: true }).waitFor({ timeout: 10000 });
    const receiptContent = await tab.locator('body').innerText();
    assertNoPrivateText(receiptContent);
    assert.ok(!receiptContent.includes(selector));
    const grantMatch = SAVED_GRANT_RE.exec(receiptContent);
    assert.ok(grantMatch);
    const grantId = grantMatch[1];
    assert.notEqual(grantId, selector);
    assert.ok(!content.includes(grantId));

    if (!reSignIn) {
      phase = 'callback replay rejected without receipt link';
      const replay = await tab.goto(completedCallbackUrl);
      assert.ok(replay);
      assert.equal(replay.status(), 400);
      assert.equal(replay.headers()['cache-control'], 'no-store');
      assert.equal(replay.headers()['referrer-policy'], 'no-referrer');
      assert.equal(await receiptLink.count(), 0);
      assert.ok(!(await tab.locator('body').innerText()).includes('Saved OAuth grant ID'));
    }
    if (!keepOpen) await tab.close();
    return { selector, receiptPath, grantId, ...(keepOpen ? { tab } : {}) };
  }

  phase = 'wrong state';
  await callback('Authorization failed', /state mismatch/);
  await checkPending();
  phase = 'token endpoint rejection';
  await callback('Authorization failed', /HTTP 4xx.*token endpoint reported a missing client secret/);
  await checkPending();
  const checkAuthenticated = async (reSignIn = false) => {
    // The callback schedules reconnection. Observe a status response from the
    // management page's refresh or regular poll before asserting its rendering.
    await Promise.all([
      page.waitForResponse(async response => {
        if (!fixturePath(new URL(response.url()), '/api/mcp/status') || response.request().method() !== 'GET') return false;
        const slot = await readStatus(response);
        if (slot.state !== 'ready') return false;
        assert.deepEqual(slot.tools, ['fixture_read', 'newly_advertised']);
        return true;
      }, { timeout: 10000 }),
      page.getByRole('button', { name: 'Refresh status' }).click(),
    ]);
    if (reSignIn) phase = 're-sign-in catalog rendering';
    await page.getByText('Connected · 2 tools', { exact: true }).waitFor();
    assert.deepEqual((await loadStatus()).tools, ['fixture_read', 'newly_advertised']);
  };
  phase = 'valid OAuth callback';
  const firstReceipt = await callback('Authorization complete');
  assert.ok(firstReceipt);
  phase = 'initial authenticated catalog';
  await checkAuthenticated();
  phase = 'initial ember_grant inspection matches receipt';
  assert.deepEqual(await inspectGrant(), {
    status: 'review_required',
    grant_id: firstReceipt.grantId,
  });
  phase = 'authenticated invocation';
  assert.equal(await invoke(), 200);
  phase = 'failed call returns original rejection';
  assert.equal(await invoke(), 401);
  phase = 'next call uses refreshed grant';
  assert.equal(await invoke(), 200);
  phase = 'refresh rotation preserves grant lineage';
  assert.deepEqual(await inspectGrant(), {
    status: 'review_required',
    grant_id: firstReceipt.grantId,
  });
  phase = 'definitive refresh rejection';
  assert.equal(await invoke(), 401);
  phase = 'reload preserves pending sign-in';
  const [reload] = await Promise.all([
    page.waitForResponse(response => new URL(response.url()).pathname === '/api/mcp/reload'
      && response.request().method() === 'POST'),
    page.getByRole('button', { name: 'Reload configuration' }).click(),
  ]);
  assert.equal(reload.status(), 200);
  assert.deepEqual((await reload.json()).failed, []);
  const renewedFlow = await checkPending();
  phase = 'revoked grant no longer serves or inspects as eligible';
  assert.equal(await invoke(), 409);
  assert.deepEqual(await inspectGrant(), {
    status: 'not_eligible',
    reason: 'native_oauth_grant_unavailable',
  });
  phase = 're-sign-in current rendered link';
  const renewedState = renewedFlow.searchParams.get('state');
  assert.ok(renewedState && renewedState !== initialFlow.searchParams.get('state'));
  const link = (await page.waitForFunction(expected => {
    const anchor = document.querySelector('a[aria-label="Sign in to public-catalog (opens in a new tab)"]');
    return anchor?.href === expected ? anchor : null;
  }, renewedFlow.href, { timeout: 10000 })).asElement();
  assert.ok(link);
  phase = 're-sign-in popup';
  const secondReceipt = await callback('Authorization complete', undefined, link, true);
  assert.ok(secondReceipt);
  assert.notEqual(secondReceipt.selector, firstReceipt.selector);
  assert.notEqual(secondReceipt.grantId, firstReceipt.grantId);
  phase = 're-sign-in ready catalog';
  await checkAuthenticated(true);
  phase = 're-sign-in authenticated invocation';
  assert.equal(await invoke(), 200);
  phase = 'replacement inspection and exact prior receipt retention';
  assert.deepEqual(await inspectGrant(), {
    status: 'review_required',
    grant_id: secondReceipt.grantId,
  });
  const receiptAuditTab = await context.newPage();
  try {
    const firstAgain = await receiptAuditTab.goto(firstReceipt.receiptPath);
    assert.ok(firstAgain);
    assert.equal(firstAgain.status(), 200);
    assert.equal(firstAgain.headers()['cache-control'], 'no-store');
    assert.equal(firstAgain.headers()['referrer-policy'], 'no-referrer');
    await receiptAuditTab.getByRole('heading', { name: 'Sign-in receipt', exact: true }).waitFor();
    const firstBody = await receiptAuditTab.locator('body').innerText();
    assertNoPrivateText(firstBody);
    assert.ok(firstBody.includes(`Saved OAuth grant ID: ${firstReceipt.grantId}`));
    assert.ok(!firstBody.includes(secondReceipt.grantId));
    assert.ok(!firstBody.includes(firstReceipt.selector));

    const secondAgain = await receiptAuditTab.goto(secondReceipt.receiptPath);
    assert.ok(secondAgain);
    assert.equal(secondAgain.status(), 200);
    assert.equal(secondAgain.headers()['cache-control'], 'no-store');
    assert.equal(secondAgain.headers()['referrer-policy'], 'no-referrer');
    await receiptAuditTab.getByRole('heading', { name: 'Sign-in receipt', exact: true }).waitFor();
    const secondBody = await receiptAuditTab.locator('body').innerText();
    assertNoPrivateText(secondBody);
    assert.ok(secondBody.includes(`Saved OAuth grant ID: ${secondReceipt.grantId}`));
    assert.ok(!secondBody.includes(firstReceipt.grantId));
    assert.ok(!secondBody.includes(secondReceipt.selector));

    const missing = await receiptAuditTab.goto('/api/mcp/oauth/receipt/00000000-0000-4000-8000-000000000000');
    assert.ok(missing);
    assert.equal(missing.status(), 404);
    assert.equal(missing.headers()['cache-control'], 'no-store');
    assert.equal(missing.headers()['referrer-policy'], 'no-referrer');
    await receiptAuditTab.getByRole('heading', { name: 'Receipt unavailable', exact: true }).waitFor();
    assert.ok(!(await receiptAuditTab.locator('body').innerText()).includes('Saved OAuth grant ID'));
  } finally {
    await receiptAuditTab.close();
  }

  phase = 'ready replacement requires the exact predecessor';
  const startPath = '/api/mcp/servers/public-catalog/reauthorize';
  const resultPath = `${startPath}/result`;
  const replacementRow = page.locator('.mcp-server-item').filter({
    has: page.getByRole('button', { name: /public-catalog.*Server enabled/ }),
  });
  const savedCopy = /Sign-in complete\. Phoenix saved the new login\./;
  const savedNotice = replacementRow.getByText(savedCopy);
  const approvalsCopy = /Review any separate tool approvals/;
  const approvalsNotice = replacementRow.getByText(approvalsCopy);
  const captureReplacementRow = async filename => {
    const text = await replacementRow.innerText();
    assertNoPrivateText(text);
    assert.doesNotMatch(text, new RegExp(UUID_PATTERN, 'i'));
    assert.doesNotMatch(text, /(?:[?&](?:access_token|code|state)=|\/api\/mcp\/oauth\/receipt\/)/);
    const evidence = process.env.RUST_EVIDENCE_DIR;
    const output = process.env.PHOENIX_MCP_FIXTURE_ARTIFACT_DIR ?? (evidence && join(evidence, 'mcp-return'));
    if (output) {
      await mkdir(output, { recursive: true });
      await replacementRow.screenshot({ path: join(output, filename), animations: 'disabled' });
    }
  };
  assert.equal((await context.request.post(startPath, { headers })).status(), 409);
  assert.equal((await context.request.post(startPath, {
    headers, data: { replace_predecessor: firstReceipt.grantId },
  })).status(), 409);
  const confirmationBody = { replace_predecessor: secondReceipt.grantId };
  for (const invalid of [
    { headers: { ...headers, 'content-type': 'application/json' }, data: '{' },
    { headers: { ...headers, 'content-type': 'text/plain' }, data: JSON.stringify(confirmationBody) },
  ]) {
    const refusal = await context.request.post(startPath, invalid);
    assert.equal(refusal.status(), 400);
    assert.equal(refusal.headers()['cache-control'], 'no-store');
  }
  const forwarded = { ...headers, 'x-real-ip': '127.0.0.1' };
  assert.equal((await context.request.post(startPath, { headers: forwarded, data: confirmationBody })).status(), 403);
  const hidden = await readStatus(await context.request.get('/api/mcp/status', { headers: forwarded }));
  assert.equal(hidden.replacement_predecessor, undefined);
  assert.equal(hidden.can_reauthorize ?? false, false);
  const visible = await context.request.get('/api/mcp/status', { headers });
  assert.equal(visible.headers()['cache-control'], 'no-store');
  assert.equal((await readStatus(visible)).replacement_predecessor, secondReceipt.grantId);
  assert.deepEqual(await inspectGrant(), { status: 'review_required', grant_id: secondReceipt.grantId });
  const openConfirmation = page.getByRole('button', { name: 'Sign in again to public-catalog' });
  await openConfirmation.click();
  const confirmation = page.getByRole('group', { name: 'Prepare sign-in for public-catalog' });
  await confirmation.getByText(/replaces the login ordinary conversations use/).waitFor();
  await confirmation.getByText(/can’t compare the old and new accounts.*may revoke.*approvals will not follow/).waitFor();
  await confirmation.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal((await loadStatus()).ready_reauthorization_attempt_id ?? null, null);

  phase = 'explicit ready replacement keeps serving the predecessor during consent';
  await openConfirmation.click();
  const [start] = await Promise.all([
    page.waitForResponse(response => fixturePath(new URL(response.url()), startPath)
      && response.request().method() === 'POST'),
    confirmation.getByRole('button', { name: 'Prepare replacement link' }).click(),
  ]);
  assert.equal(start.status(), 200);
  assert.deepEqual(start.request().postDataJSON(), { replace_predecessor: secondReceipt.grantId });
  assert.equal(start.headers()['cache-control'], 'no-store');
  const prepared = await start.json();
  const ready = await loadStatus();
  assert.equal(ready.state, 'ready');
  assert.equal(ready.ready_reauthorization_status, 'pending');
  assert.equal(ready.ready_reauthorization_attempt_id, prepared.attempt_id);
  assert.equal((await inspectGrant()).grant_id, secondReceipt.grantId);
  assert.equal(await invoke(), 200);
  const replacementLink = page.getByRole('link', { name: /^Continue to .* for public-catalog/ });
  await replacementLink.waitFor();
  assert.equal(await replacementLink.getAttribute('href'), prepared.authorization_url);
  assert.equal(await savedNotice.count(), 0);
  assert.equal(await approvalsNotice.count(), 0);

  phase = 'store outage hides the ready replacement link in the original tab';
  const setTokenReadUnavailable = async unavailable => {
    const response = await context.request.post('/api/test/mcp/token-read-unavailable', {
      headers: { ...headers, 'content-type': 'application/json' }, data: JSON.stringify(unavailable),
      timeout: 10000,
    });
    assert.equal(response.status(), 204);
  };
  await setTokenReadUnavailable(true);
  const unavailable = await loadStatus();
  assert.equal(unavailable.state, 'ready');
  assert.equal(unavailable.ready_reauthorization_status, 'unavailable');
  assert.equal(unavailable.ready_reauthorization_attempt_id, undefined);
  assert.equal(unavailable.pending_oauth_url ?? null, null);
  assert.equal(unavailable.replacement_predecessor, undefined);
  assert.equal(unavailable.can_reauthorize ?? false, false);
  const refreshReplacementStatus = page.getByRole('button', { name: 'Refresh status' });
  await refreshReplacementStatus.click();
  const checkSignIn = page.getByRole('button', { name: 'Check sign-in status' });
  await checkSignIn.waitFor();
  await checkSignIn.click();
  await page.getByText('Couldn’t check this sign-in. Check status to recover the link.').waitFor();
  assert.equal(await page.locator('a[href*="/authorize?"]').count(), 0);
  assert.equal(await replacementLink.count(), 0);
  assert.equal(await openConfirmation.count(), 0);
  assert.equal(await savedNotice.count(), 0);
  assert.equal(await approvalsNotice.count(), 0);
  await captureReplacementRow('rust-replacement-stale.png');
  const refused = await context.request.post(startPath, { headers, data: confirmationBody });
  assert.equal(refused.status(), 409);
  assert.ok(!(await refused.text()).includes(prepared.authorization_url));

  phase = 'store recovery revalidates the original link without starting over';
  await setTokenReadUnavailable(false);
  await refreshReplacementStatus.click();
  await replacementLink.waitFor();
  assert.equal(await replacementLink.getAttribute('href'), prepared.authorization_url);
  const recovered = await loadStatus();
  assert.equal(recovered.ready_reauthorization_status, 'pending');
  assert.equal(recovered.ready_reauthorization_attempt_id, prepared.attempt_id);

  phase = 'explicit ready replacement yields a new exact receipt, not approval';
  // Pause periodic polling so it cannot stand in for the return-to-tab event.
  await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now()) + 500));
  const replacement = await callback('Authorization complete', undefined, replacementLink, true, { keepOpen: true });
  assert.ok(replacement);
  assert.notEqual(replacement.grantId, secondReceipt.grantId);
  assert.deepEqual(await inspectGrant(), { status: 'review_required', grant_id: replacement.grantId });
  assert.equal(await invoke(), 200);

  phase = 'return to the original tab checks the exact replacement without Refresh';
  assert.equal(await savedNotice.count(), 0);
  assert.equal(await approvalsNotice.count(), 0);
  await page.evaluate(() => {
    window.addEventListener('focus', () => { window.__mcpFixtureReturned = true; }, { once: true });
  });
  const [result] = await Promise.all([
    page.waitForResponse(response => {
      const url = new URL(response.url());
      return fixturePath(url, resultPath) && response.request().method() === 'GET'
        && url.searchParams.get('attempt_id') === prepared.attempt_id;
    }),
    (async () => {
      await page.bringToFront();
      // Headless Chromium may consider both tabs focused. Exercise the same event path if needed.
      await page.evaluate(() => {
        if (!window.__mcpFixtureReturned) window.dispatchEvent(new Event('focus'));
      });
    })(),
  ]);
  assert.deepEqual([...new URL(result.url()).searchParams.keys()], ['attempt_id']);
  assert.equal(result.status(), 200);
  assert.equal(result.headers()['cache-control'], 'no-store');
  assert.deepEqual(await result.json(), { status: 'saved' });
  await savedNotice.waitFor();
  await approvalsNotice.waitFor();
  await captureReplacementRow('rust-replacement-saved.png');
  await replacement.tab.close();
  const ended = await loadStatus();
  assert.equal(ended.ready_reauthorization_status, 'no_pending_attempt');
  assert.equal(ended.ready_reauthorization_attempt_id, undefined);
  assert.equal(await replacementRow.locator('a[href*="/authorize?"]').count(), 0);

  phase = 'a different attempt and a fresh tab cannot claim that this login was saved';
  const otherResult = await context.request.get(resultPath, {
    headers, params: { attempt_id: '00000000-0000-4000-8000-000000000000' },
  });
  assert.equal(otherResult.status(), 200);
  assert.deepEqual(await otherResult.json(), { status: 'unverified' });
  const otherTab = await context.newPage();
  try {
    await otherTab.goto('/settings/mcp');
    await otherTab.getByRole('button', { name: 'Sign in again to public-catalog' }).waitFor();
    assert.equal(await otherTab.getByText(savedCopy).count(), 0);
    assert.equal(await otherTab.getByText(approvalsCopy).count(), 0);
  } finally {
    await otherTab.close();
  }
}

let browser;
let phase = 'launch';
try {
  const scenario = process.env.PHOENIX_MCP_FIXTURE_SCENARIO ?? 'public-client';
  if (scenario !== 'public-client') {
    phase = 'Desktop isolation';
    assert.ok(['gmail-desktop-management', 'gmail-desktop-removal', 'gmail-desktop-legacy-recovery'].includes(scenario));
    requireDesktopIsolation();
    phase = 'launch';
  }
  browser = await chromium.launch({
    headless: true,
    executablePath: process.env.PHOENIX_CHROME_EXECUTABLE,
    timeout: 15000,
    // The Desktop consent URL is fulfilled in-process. Reject DNS even if a
    // request (such as a redirected navigation) bypasses Playwright routing.
    args: scenario.startsWith('gmail-desktop-')
      ? ['--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']
      : [],
  });
  const baseURL = process.env.PHOENIX_MCP_FIXTURE_BASE;
  const password = process.env.PHOENIX_MCP_FIXTURE_PASSWORD;
  if (scenario === 'gmail-desktop-management') {
    phase = 'management saved but ineligible';
    await qualifyDesktopManagement(browser, baseURL, password);
  } else if (scenario === 'gmail-desktop-removal') {
    phase = 'management inventory after config loss';
    await qualifyDesktopRemoval(browser, baseURL, password);
  } else if (scenario === 'gmail-desktop-legacy-recovery') {
    phase = 'legacy owner recovery';
    await qualifyDesktopLegacyRecovery(browser, baseURL, password);
  } else {
    assert.equal(scenario, 'public-client');
    await qualifyPublicClient(browser, baseURL, password);
  }
  console.log(`Chromium MCP scenario passed: ${scenario}`);
} catch {
  // Playwright errors can contain full OAuth URLs. Report only a fixed phase name.
  console.error(`MCP first-sign-in journey failed at ${phase}`);
  process.exitCode = 1;
} finally {
  try {
    await browser?.close();
  } catch {
    console.error('MCP first-sign-in journey failed at browser cleanup');
    process.exitCode = 1;
  }
}
