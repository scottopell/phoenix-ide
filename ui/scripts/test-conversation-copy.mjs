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
  const composer = page.locator('textarea:visible');
  await composer.fill('See @Renamed');
  await page.getByRole('option', { name: /Renamed conversation/ }).waitFor();
  await composer.press('Enter');
  assert.equal(await composer.inputValue(), `See [Renamed conversation](@conv:${id}) `);
  await composer.fill(`@${id}`);
  await page.getByRole('option', { name: /Renamed conversation/ }).waitFor();
  await composer.press('Escape');
  assert.equal(await composer.inputValue(), `@${id}`, 'Escape keeps the literal draft');
  console.log('Composer picks a stable conversation reference by title; UUID matching and Escape work.');
  console.log('Sidebar and keyboard header copy the same unpinned UUID URL; it reopens the renamed, multi-transcript conversation.');

  const ember = new URL(buildLadleStoryUrl(base, 'conversation-copy--ember-references', { fixtureBrowserHistory: '1' }));
  await page.goto(ember.href);
  const emberComposer = page.locator('textarea:visible');
  const otherId = 'fedcba98-7654-4321-8321-fedcba987654';
  await emberComposer.fill('Please give @Release readiness');
  await page.getByRole('option', { name: new RegExp(id) }).waitFor();
  await page.getByRole('option', { name: new RegExp(otherId) }).waitFor();
  await page.getByRole('option', { name: new RegExp(id) }).click();
  await emberComposer.press('End');
  await emberComposer.pressSequentially('the latest guidance from @conv:Release readiness /rollout');
  await page.getByRole('option', { name: new RegExp(otherId) }).waitFor();
  await emberComposer.press('Enter');
  await emberComposer.pressSequentially('without duplicating work.');
  const request = `Please give [Release readiness](@conv:${id}) the latest guidance from [Release readiness \\/rollout](@conv:${otherId}) without duplicating work.`;
  assert.equal(await emberComposer.inputValue(), request);
  const html = page.locator('html');
  assert.equal(await html.getAttribute('data-product-conversation-fixture-send-count'), null, 'selection did not send');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await page.waitForFunction(() => document.documentElement.dataset.productConversationFixtureSendCount === '1');
  assert.equal(await html.getAttribute('data-product-conversation-fixture-last-sent-text'), request);
  console.log('Ember: two similarly named conversations in one draft, no send on selection, exactly one request with both stable references.');

  const assertMenuCopies = async (layout) => {
    const header = page.getByTestId('product-conversation-page').locator('header.product-conversation-page__header');
    const title = await header.getByRole('heading', { level: 1 }).textContent();
    const trigger = header.getByLabel('Conversation actions', { exact: true });
    await trigger.click();
    const panel = header.locator('.product-conversation-page__action-panel');
    const [headerBox, panelBox] = await Promise.all([header.boundingBox(), panel.boundingBox()]);
    assert.ok(headerBox && panelBox, `${layout}: visible copy menu`);
    const right = box => box.x + box.width;
    assert.ok(panelBox.x >= headerBox.x && right(panelBox) <= right(headerBox),
      `${layout}: copy menu [${panelBox.x}, ${right(panelBox)}] must fit in the conversation column [${headerBox.x}, ${right(headerBox)}]`);
    const clippedLabels = await panel.getByRole('button', { name: /^Copy / }).evaluateAll(buttons => buttons
      .filter(button => button.scrollWidth > button.clientWidth)
      .map(button => button.textContent));
    assert.deepEqual(clippedLabels, [], `${layout}: copy labels fit inside their buttons`);
    await panel.getByRole('button', { name: 'Copy title', exact: true }).click();
    await panel.getByText('Copied.', { exact: true }).waitFor();
    assert.equal(await readClipboard(), title);
    console.log(`${layout}: copy menu fits and copies.`);
    return panel;
  };

  fixture.searchParams.delete('renamed');
  fixture.searchParams.set('shortTitle', '1');
  for (const width of [1280, 1279, 390, 320]) {
    await page.setViewportSize({ width, height: 900 });
    await page.goto(fixture.href);
    await page.getByRole('heading', { name: 'A', exact: true }).waitFor();
    const panel = await assertMenuCopies(`Short title at ${width}px`);
    if (width === 390) {
      const macLink = 'phoenix://conversation/' + id + '?origin=' + encodeURIComponent(fixture.origin);
      await panel.getByRole('button', { name: 'Copy Mac deep link', exact: true }).click();
      await page.waitForFunction(async expected => (await navigator.clipboard.readText()) === expected, macLink);
    }
  }

  await page.setViewportSize({ width: 1280, height: 900 });
  const longTitle = new URL(buildLadleStoryUrl(base, 'conversation-copy--copy-link', { longTitle: '1' }));
  await page.goto(longTitle.href);
  const heading = page.getByRole('heading', { name: /^A desktop conversation about preserving/ });
  assert.ok(await heading.evaluate(element => element.scrollWidth > element.clientWidth), 'desktop title is truncated');
  await assertMenuCopies('Long title on desktop');

  const history = new URL(buildLadleStoryUrl(base, 'product-conversation--history-read-only'));
  await page.goto(history.href);
  await page.getByTestId('product-conversation-history').waitFor();
  await assertMenuCopies('Read-only History on desktop');

  longTitle.searchParams.set('fixtureEntry', `/product-conversations/${id}?viewer=message&presentation=pane&message=6&message_id=work-2`);
  history.searchParams.set('fixtureEntry', '/product-conversations/fixture-product-conversation?viewer=message&presentation=pane&message=4&message_id=history-4');
  for (const [layout, url] of [['Long title', longTitle], ['Read-only History', history]]) {
    await page.goto(url.href);
    const divider = page.getByRole('separator', { name: 'Resize viewer pane' });
    await divider.press('Home');
    assert.equal(await divider.getAttribute('aria-valuenow'), await divider.getAttribute('aria-valuemax'));
    await assertMenuCopies(`${layout} beside maximized message viewer`);
  }
} finally {
  await browser.close();
}
