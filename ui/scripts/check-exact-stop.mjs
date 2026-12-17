// Launched by rendered_stop_reaches_only_its_execution_after_reconnect.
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
    const post = async (url, data) => {
      const response = await context.request.post(url, { data, timeout: 20_000 });
      assert.ok(response.ok(), `${url}: ${response.status()} ${await response.text()}`);
    };
    await post(`${origin}/api/auth/login`, { password: 'test-password' });
    const admit = (text) => post(`${conversation}/chat`, {
      text, message_id: randomUUID(), expansion_policy: 'literal_text',
    });
    const receipt = async () => {
      const response = await context.request.get(receiptUrl);
      assert.ok(response.ok());
      return response.json();
    };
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
    await post(`${origin}/api/__test/release-first-stop-turn`);
    await firstPage.getByText('A completed normally', { exact: true }).waitFor();
    await firstPage.getByRole('button', { name: 'Stop', exact: true }).waitFor({ state: 'hidden' });

    await admit('Successor turn');
    const reconnected = await context.newPage();
    await reconnected.goto(pageUrl);
    const stopB = reconnected.getByRole('button', { name: 'Stop', exact: true });
    // Actionability confirms the reconnect delivered an occurrence for B, without clicking yet.
    await stopB.click({ trial: true });
    const staleReply = firstPage.waitForResponse(isStop);
    forwardA.resolve();
    const stale = await staleReply;
    assert.ok(stale.ok());
    assert.deepEqual(await stale.json(), { ok: true, no_op: true });
    await firstPage.getByText('Stop did not cancel a turn', { exact: true }).waitFor();
    assert.equal(await receipt(), null);

    const matchingReply = reconnected.waitForResponse(isStop);
    await stopB.click();
    const matched = await matchingReply;
    assert.ok(matched.ok());
    assert.deepEqual(await matched.json(), { ok: true });
    const selectorB = occurrence(matched.request());
    assert.notEqual(selectorA, selectorB);
    const [turnId, generation] = selectorB.split(':');
    await reconnected.getByText(`Cancellation history · turn ${turnId}: Stopped by an explicit Stop`, { exact: true }).waitFor();
    assert.deepEqual(await receipt(), {
      kind: 'explicit_stop', transcript_id: transcript, turn_id: turnId,
      settled_generation: String(BigInt(generation) + 1n),
    });
  } finally {
    await browser.close();
  }
} finally {
  await vite.close();
}
