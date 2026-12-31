import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { buildLadleStoryUrl } from './capture-ladle-surface.mjs';

// Start the UI's Ladle server first (pnpm ladle).
const base = process.env.LADLE_URL ?? 'http://127.0.0.1:61123/';
const fixture = new URL(buildLadleStoryUrl(base, 'conversation-copy--copy-link', { fixtureBrowserHistory: '1' }));
const id = '12345678-1234-4234-8234-123456789abc';
const browser = await chromium.launch();
try {
  const context = await browser.newContext({ permissions: ['clipboard-read', 'clipboard-write'] });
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
  await page.evaluate(() => Object.defineProperty(navigator.clipboard, 'writeText', {
    value: () => Promise.reject(new Error('clipboard permission denied')),
  }));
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
} finally {
  await browser.close();
}
