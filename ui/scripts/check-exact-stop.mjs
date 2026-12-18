// Launched by rendered_stop_reaches_only_its_execution.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const [apiPort, transcript, executablePath] = process.argv.slice(2);
assert.match(apiPort, /^\d+$/);
process.env.VITE_API_PORT = apiPort;
process.env.VITE_API_SCHEME = 'http';
delete process.env.VITE_HTTPS_CERT;
delete process.env.VITE_HTTPS_KEY;
delete process.env.PHOENIX_LADLE;
const vite = await createServer({ server: { host: '127.0.0.1', port: 0 } });
try {
  await vite.listen();
  const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
  const conversation = `${origin}/api/conversations/${encodeURIComponent(transcript)}`;
  const stopUrl = `${conversation}/cancel`;
  const receiptUrl = `${conversation}/last-direct-turn-cancellation`;
  const pageUrl = `${origin}/c/${encodeURIComponent(transcript)}`;
  const browser = await chromium.launch({ executablePath });
  try {
    const context = await browser.newContext({ serviceWorkers: 'block' });
    context.setDefaultTimeout(25_000);
    // Use Chromium's same-origin requests, including its fetch metadata and
    // session cookie, rather than the out-of-page API request client.
    const setup = await context.newPage();
    const setupUrl = `${origin}/__test/exact-stop-setup`;
    await setup.route(setupUrl, (route) => route.fulfill({
      contentType: 'text/html', body: '<!doctype html><title>Exact Stop fixture</title>',
    }));
    await setup.goto(setupUrl);
    const request = async (url, method, data) => {
      const { ok, status, body } = await setup.evaluate(async ({ url, method, data }) => {
        const response = await fetch(url, {
          method,
          ...(data === undefined ? {} : {
            headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(data),
          }),
          signal: AbortSignal.timeout(20_000),
        });
        return { ok: response.ok, status: response.status, body: await response.text() };
      }, { url, method, data });
      assert.ok(ok, `${url}: ${status} ${body}`);
      return body;
    };
    const post = (url, data) => request(url, 'POST', data);
    await post(`${origin}/api/auth/login`, { password: 'test-password' });
    const admit = (text) => post(`${conversation}/chat`, {
      text, message_id: randomUUID(), expansion_policy: 'literal_text',
    });
    const receipt = async () => JSON.parse(await request(receiptUrl, 'GET'));
    const occurrence = (request) => {
      assert.equal(request.method(), 'POST');
      assert.equal(request.headers()['content-type'], 'application/vnd.phoenix.exact-stop+json');
      const value = request.postDataJSON().expected_occurrence;
      assert.match(value, /^\d+:\d+$/);
      return value;
    };
    const isStop = (response) => response.url() === stopUrl && response.request().method() === 'POST';

    const firstPage = await context.newPage();
    const forwardA = Promise.withResolvers();
    await firstPage.route(stopUrl, async (route) => {
      await forwardA.promise;
      await route.continue();
    });
    await admit('First turn');
    await firstPage.goto(pageUrl);
    const sentA = firstPage.waitForRequest(stopUrl);
    await firstPage.getByRole('button', { name: 'Stop', exact: true }).click();
    const selectorA = occurrence(await sentA);
    // The fixture responds after AgentDone and a durable Completed check for A.
    await post(`${origin}/api/__test/release-first-stop-turn`);
    await firstPage.getByText('A completed normally', { exact: true }).waitFor();

    await admit('Successor turn');
    const secondPage = await context.newPage();
    await secondPage.goto(pageUrl);
    await secondPage.getByTestId('product-conversation-composer').waitFor();
    const stopB = secondPage.getByRole('button', { name: 'Stop', exact: true });
    // A fresh page attachment renders an enabled Stop for the active successor.
    await stopB.click({ trial: true });
    const staleReply = firstPage.waitForResponse(isStop);
    forwardA.resolve();
    const stale = await staleReply;
    assert.ok(stale.ok());
    assert.deepEqual(await stale.json(), { ok: true, no_op: true });
    await firstPage.getByText('Stop did not cancel a turn', { exact: true }).waitFor();
    assert.equal(await receipt(), null);

    const matchingReply = secondPage.waitForResponse(isStop);
    await stopB.click();
    const matched = await matchingReply;
    assert.ok(matched.ok());
    assert.deepEqual(await matched.json(), { ok: true });
    const selectorB = occurrence(matched.request());
    const [turnId, generation] = selectorB.split(':');
    assert.notEqual(turnId, selectorA.split(':')[0]);
    assert.deepEqual(await receipt(), {
      kind: 'explicit_stop', transcript_id: transcript, turn_id: turnId,
      settled_generation: String(BigInt(generation) + 1n),
    });
    await secondPage.getByText(`Cancellation history · turn ${turnId}: Stopped by an explicit Stop`, { exact: true }).waitFor();
  } finally {
    await browser.close();
  }
} finally {
  await vite.close();
}
