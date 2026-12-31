import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { buildLadleStoryUrl } from './capture-ladle-surface.mjs';

// Start the UI's Ladle server first (pnpm ladle).
const base = process.env.LADLE_URL ?? 'http://127.0.0.1:61123/';
const fixture = new URL(buildLadleStoryUrl(base, 'conversation-copy--copy-link', { fixtureBrowserHistory: '1' }));
const id = '12345678-1234-4234-8234-123456789abc';
const browser = await chromium.launch();
try {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    permissions: ['clipboard-read', 'clipboard-write'],
  });
  const page = await context.newPage();
  await page.route('**/api/**', route => route.abort('blockedbyclient'));
  fixture.searchParams.set('fixtureEntry', `/product-conversations/${id}?source_transcript=row-root#message-first`);
  await page.goto(fixture.href);
  await page.getByRole('heading', { name: 'Original conversation' }).waitFor();
  const originalUrl = page.url();
  assert.match(new URL(originalUrl).hash, /source_transcript=row-root#message-first$/);
  const readClipboard = () => page.evaluate(() => navigator.clipboard.readText());

  const rowMenu = page.getByRole('button', { name: 'Actions for conversation Original conversation' });
  await rowMenu.click();
  await page.getByRole('button', { name: 'Copy link', exact: true }).click();
  await page.getByText('Copied.', { exact: true }).waitFor();
  const copied = await readClipboard();
  assert.equal(copied, `${fixture.origin}/c/${id}`);
  assert.equal(page.url(), originalUrl, 'copy did not navigate');
  await rowMenu.click();

  await page.getByLabel('Conversation actions', { exact: true }).focus();
  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  // Force the legacy clipboard path, which must keep focus and feedback inside the menu.
  await page.evaluate(async () => {
    await navigator.clipboard.writeText('before keyboard copy');
    Object.defineProperty(navigator.clipboard, 'writeText', {
      value: () => Promise.reject(new Error('clipboard permission denied')),
    });
  });
  await page.keyboard.press('Enter');
  await page.getByText('Copied.', { exact: true }).waitFor();
  assert.equal(await page.locator(':focus').textContent(), 'Copy link');
  assert.equal(await readClipboard(), copied, 'keyboard copy from header matches sidebar');

  fixture.searchParams.set('renamed', '1');
  fixture.searchParams.set('fixtureEntry', new URL(copied).pathname);
  await page.goto(fixture.href);
  await page.getByRole('heading', { name: 'Renamed conversation' }).waitFor();
  assert.ok(!new URL(page.url()).hash.includes('source_transcript'));
  console.log('Sidebar and keyboard header copy the same unpinned UUID URL; it reopens the renamed, multi-transcript conversation.');

  fixture.searchParams.delete('renamed');
  fixture.searchParams.set('shortTitle', '1');
  for (const width of [1280, 1279, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await page.goto(fixture.href);
    await page.locator('main[data-product-conversation-fixture-ready]').waitFor();
    await page.getByRole('heading', { name: 'A', exact: true }).waitFor();
    const pane = page.getByTestId('product-conversation-page');
    const trigger = pane.getByLabel('Conversation actions', { exact: true });
    await trigger.click();
    const panel = pane.locator('.product-conversation-page__action-panel');
    const [paneBox, triggerBox, panelBox] = await Promise.all([
      pane.boundingBox(), trigger.boundingBox(), panel.boundingBox(),
    ]);
    assert.ok(paneBox && triggerBox && panelBox, `visible copy menu at ${width}px`);
    const right = box => box.x + box.width;
    assert.ok(panelBox.x >= paneBox.x && right(panelBox) <= right(paneBox),
      `at ${width}px the copy menu [${panelBox.x}, ${right(panelBox)}] must fit in the conversation pane [${paneBox.x}, ${right(paneBox)}]`);
    if (width <= 1279) {
      assert.ok(Math.abs(right(panelBox) - right(triggerBox)) < 1,
        `at ${width}px the copy menu must still align to the right edge of its trigger`);
    }
    await panel.getByRole('button', { name: 'Copy title', exact: true }).click();
    await panel.getByText('Copied.', { exact: true }).waitFor();
    assert.equal(await readClipboard(), 'A');
    console.log(`Short title: copy menu fits and copies at ${width}px.`);
  }
} finally {
  await browser.close();
}
