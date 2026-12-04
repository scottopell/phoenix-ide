import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { runSurfaceCapture } from './capture-ladle-surface.mjs';

const storyIds = [
  'initial-failure',
  'alias-fallback-initial-failure',
  'loaded-stale-upcoming',
  'retry-mutation-rejection',
  'compact-due',
  'compact-scheduled',
  'compact-cancelled',
  'compact-empty',
];
const viewports = [
  { name: 'mobile-375x667', width: 375, height: 667, isMobile: true, hasTouch: true },
  { name: 'mobile-390x844', width: 390, height: 844, isMobile: true, hasTouch: true },
  { name: 'mobile-393x852', width: 393, height: 852, isMobile: true, hasTouch: true },
  { name: 'desktop', width: 1440, height: 900 },
  { name: 'desktop-1600x1000', width: 1600, height: 1000 },
];

const frames = (page) => page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const rect = (selector) => {
  const bounds = document.querySelector(selector)?.getBoundingClientRect();
  return bounds ? { x: bounds.x, y: bounds.y, width: bounds.width, height: bounds.height, bottom: bounds.bottom } : null;
};

/** The single next-wake status item: mobile glyph in the collapsed bar, desktop popover trigger. */
function wakeItem(page) {
  return page.locator('.statebar-reminder');
}

/** Open the reminder list: mobile expands the StateBar drawer, desktop opens the item's popover. */
async function openReminders(page, viewport) {
  if (viewport.isMobile) {
    const chevron = page.locator('.statebar-chevron');
    if (await chevron.getAttribute('aria-expanded') === 'false') await chevron.click();
    const region = page.getByRole('region', { name: 'Reminders' });
    await region.waitFor({ state: 'visible' });
    return region;
  }
  const item = page.locator('button.statebar-reminder');
  if (await item.getAttribute('aria-expanded') === 'false') await item.click();
  const dialog = page.getByRole('dialog', { name: 'Reminders' });
  await dialog.waitFor({ state: 'visible' });
  return dialog;
}

async function closeReminders(page, viewport) {
  if (viewport.isMobile) {
    await page.locator('.statebar-chevron').click();
    assert.equal(await page.getByRole('region', { name: 'Reminders' }).count(), 0, 'collapsing the drawer hides the reminder list');
    return;
  }
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('button.statebar-reminder').getAttribute('aria-expanded'), 'false', 'Escape closes the popover');
  assert.equal(await page.evaluate(() => document.activeElement?.classList.contains('statebar-reminder')), true, 'Escape returns focus to the trigger');
  assert.equal(await page.getByRole('dialog').count(), 0, 'closed popover leaves no dialog node');
}

async function wakeLabel(page, viewport) {
  if (viewport.isMobile && await page.locator('.statebar-chevron').getAttribute('aria-expanded') === 'true') {
    return (await page.locator('.statebar-reminder-drawer-heading').textContent())?.trim();
  }
  return (await wakeItem(page).textContent())?.trim();
}

// Desktop labels read "next wake …" / "wake unknown"; the mobile glyph shows the bare time / "?".
const COMBINED = /^1 due · (next wake )?\S.*\d\d:\d\d/;
const SCHEDULED = /^(next wake )?\S.*\d\d:\d\d/;
const UNKNOWN = /^(wake unknown|\?)$/;

async function assertComposerInViewport(page, viewport, label) {
  const composer = await page.evaluate(rect, '#input-area');
  assert.ok(composer?.height > 0 && composer.y >= 0 && composer.bottom <= viewport.height, `${label}: composer must remain inside the viewport`);
  const doc = await page.evaluate(() => ({ width: document.documentElement.clientWidth, scrollWidth: document.documentElement.scrollWidth }));
  assert.ok(doc.scrollWidth <= doc.width + 1, `${label}: horizontal overflow`);
  return composer;
}

const requestCount = (page) => page.evaluate(() => Number(document.documentElement.dataset['productConversationFixtureReminderRequests']));

runSurfaceCapture({
  surface: 'product-conversation-reminders',
  storyPrefix: 'product-conversation--reminders-',
  readyAttribute: 'data-reminders-fixture-ready',
  outDir: process.env.REMINDERS_QA_OUT ?? 'qa-artifacts/reminders',
  viewportMatrix: viewports,
  expectedConsoleErrors: new Map(storyIds.map((id) => [id, ['Network response 503', 'Network response 409']])),
  captureStory: async ({ page, id, outDir, viewport }) => {
    assert.ok(storyIds.includes(id), `Unexpected Reminders story: ${id}`);
    await mkdir(outDir, { recursive: true });
    const journey = [];
    const retry = page.getByRole('button', { name: 'Retry reminders' });
    assert.equal(await page.locator('.reminders-panel').count(), 0, 'no reminders panel above the composer');

    if (id.endsWith('initial-failure')) {
      await wakeItem(page).waitFor({ state: 'visible' });
      assert.match(await wakeLabel(page, viewport), UNKNOWN, 'initial GET failure shows an unknown wake, not an empty claim');
      const transcriptSelector = id === 'alias-fallback-initial-failure' ? '.conversation-alias-fallback #app .conversation-column #chat-view' : '.product-conversation-page__transcript';
      const initialFailure = await page.evaluate(({ selectors }) => Object.fromEntries(selectors.map((selector) => {
        const bounds = document.querySelector(selector)?.getBoundingClientRect();
        return [selector, bounds ? { x: bounds.x, y: bounds.y, width: bounds.width, height: bounds.height, bottom: bounds.bottom } : null];
      })), { selectors: ['.statebar-reminder', '#input-area', transcriptSelector] });
      assert.ok(initialFailure['.statebar-reminder'].height < 44, 'failed fetch stays a compact status item');
      assert.ok(initialFailure[transcriptSelector]?.height > 0, 'failed fetch must render the route transcript');
      await assertComposerInViewport(page, viewport, 'initial failure');
      const initialStem = `${id}--${viewport.name}--initial-failure`;
      await page.screenshot({ path: path.join(outDir, `${initialStem}.png`), fullPage: false });
      await writeFile(path.join(outDir, `${initialStem}.json`), JSON.stringify({ id, viewport, geometry: initialFailure }, null, 2));
      await openReminders(page, viewport);
      await retry.focus();
      assert.equal(await retry.evaluate((button) => document.activeElement === button), true, 'Retry must be keyboard-focusable');
      if (id === 'alias-fallback-initial-failure') await retry.press('Enter');
      else await retry.click();
      await page.getByText('Check the release candidate').waitFor({ state: 'visible' });
      assert.match(await wakeLabel(page, viewport), /^1 due · next wake /, 'retry restores the combined due + next-wake item (drawer heading / desktop label)');
      journey.push('initial GET failure → wake unknown → open → retry → due + scheduled reminders listed');
    } else if (id === 'loaded-stale-upcoming') {
      await wakeItem(page).waitFor({ state: 'visible' });
      assert.match(await wakeLabel(page, viewport), COMBINED, 'due reminders stay discoverable next to the next wake');
      await openReminders(page, viewport);
      await page.getByText('Deadline reached').waitFor({ state: 'visible' });
      await page.evaluate(() => window.dispatchEvent(new Event('focus')));
      await retry.waitFor({ state: 'visible' });
      await page.getByText('Deadline reached').waitFor({ state: 'visible' });
      await page.getByText('Check the release candidate').waitFor({ state: 'visible' });
      journey.push('loaded due/upcoming reminders → focus refresh failure retains both with stale warning');
    } else if (id.startsWith('compact-')) {
      const wakes = id === 'compact-due' || id === 'compact-scheduled';
      if (!wakes) {
        await frames(page);
        assert.equal(await wakeItem(page).count(), 0, `${id}: nothing to wake renders no status item`);
        await assertComposerInViewport(page, viewport, id);
        await page.screenshot({ path: path.join(outDir, `${id}--${viewport.name}--collapsed.png`), fullPage: false });
        journey.push(`${id} → no status item; composer remains visible`);
        return true;
      }
      const expected = id === 'compact-due' ? /^1 due$/ : SCHEDULED;
      await wakeItem(page).waitFor({ state: 'visible' });
      assert.match(await wakeLabel(page, viewport), expected, 'status item reflects server state');
      assert.equal(await page.locator('.reminder-card').count(), 0, 'closed item hides details');
      const composer = await assertComposerInViewport(page, viewport, `${id} collapsed`);
      const collapsedStem = `${id}--${viewport.name}--collapsed`;
      await page.screenshot({ path: path.join(outDir, `${collapsedStem}.png`), fullPage: false });
      const textarea = page.locator('#input-area textarea').first();
      const transcript = page.locator('.product-conversation-page__transcript .message-virtual-transcript');
      await transcript.evaluate((node) => { node.scrollTop = (node.scrollHeight - node.clientHeight) / 2; });
      await frames(page);
      const scrollBefore = await transcript.evaluate((node) => node.scrollTop);
      assert.ok(scrollBefore > 0, 'refresh starts at a nonzero transcript reading position');
      await textarea.focus();
      const before = await requestCount(page);
      await page.evaluate(() => window.dispatchEvent(new Event('focus')));
      await page.waitForFunction((count) => Number(document.documentElement.dataset['productConversationFixtureReminderRequests']) > count, before);
      await frames(page);
      assert.equal(await page.locator('.reminder-card').count(), 0, 'background refresh keeps details closed');
      assert.equal(await textarea.evaluate((node) => document.activeElement === node), true, 'background refresh keeps composer focus');
      assert.deepEqual(await page.evaluate(rect, '#input-area'), composer, 'background refresh keeps composer geometry');
      assert.equal(await transcript.evaluate((node) => node.scrollTop), scrollBefore, 'background refresh keeps the transcript reading position');

      const list = await openReminders(page, viewport);
      const expectedText = Array.from({ length: 18 }, (_, index) => `Line ${index + 1}: review the deployment checklist, confirm the service owner, inspect the latest monitoring evidence, and record any follow-up before the scheduled release window.`).join('\n');
      assert.equal(await list.locator('.reminder-card p').textContent(), expectedText, 'open list renders exact full long text');
      const container = await list.boundingBox();
      assert.ok(container.y >= 0 && container.y + container.height <= viewport.height, 'reminder list container stays inside the viewport');
      const statebar = await page.locator('#state-bar').boundingBox();
      if (!viewport.isMobile) assert.ok(container.y + container.height <= statebar.y + 1, `desktop popover never runs under the status bar: ${JSON.stringify({ container, statebar })}`);
      assert.match(await list.locator('.reminder-card p').getAttribute('class'), /reminder-card__text--clamped/, 'long text starts clamped');
      const time = await list.locator('.reminder-card time').boundingBox();
      assert.ok(time && time.y + time.height <= container.y + container.height, 'wake time visible without scrolling');
      if (id === 'compact-scheduled') {
        const cancelBox = await list.getByRole('button', { name: 'Cancel reminder' }).boundingBox();
        assert.ok(cancelBox && cancelBox.y + cancelBox.height <= container.y + container.height, 'row actions visible without scrolling past the text');
        await list.getByRole('button', { name: 'Reschedule' }).waitFor({ state: 'visible' });
        const cancel = list.getByRole('button', { name: 'Cancel reminder' });
        await cancel.waitFor({ state: 'visible' });
        if (viewport.isMobile) assert.ok((await cancel.boundingBox()).height >= 44, 'mobile cancel control is at least 44px tall');
      } else {
        assert.equal(await list.getByRole('button', { name: /Reschedule|Cancel reminder/ }).count(), 0, 'due reminders have no mutation actions');
      }
      const revision = await page.locator('.reminder-list').getAttribute('data-reminder-revisions');
      if (!viewport.isMobile) {
        assert.equal(await page.evaluate(() => document.querySelector('[role="dialog"]')?.contains(document.activeElement)), true, 'opening the popover moves focus into it');
      } else {
        await textarea.focus();
      }
      const focusedBefore = await page.evaluate(() => document.activeElement?.outerHTML);
      const openRequests = await requestCount(page);
      await page.evaluate(() => window.dispatchEvent(new Event('focus')));
      await page.waitForFunction((count) => Number(document.documentElement.dataset['productConversationFixtureReminderRequests']) > count, openRequests);
      await page.waitForFunction((previous) => document.querySelector('.reminder-list')?.getAttribute('data-reminder-revisions') !== previous, revision);
      await frames(page);
      assert.equal(await list.isVisible(), true, 'background refresh keeps the list open');
      const listScroll = await page.locator('.reminder-list').evaluate((node) => node.closest('.statebar-reminder-popover, .statebar-mobile-section--reminders')?.scrollTop ?? 0);
      assert.ok(listScroll >= 0, 'reminder list scroll container present');
      assert.equal(await page.evaluate(() => document.activeElement?.outerHTML), focusedBefore, 'background refresh while open does not move focus');
      await assertComposerInViewport(page, viewport, `${id} open`);
      const expandedStem = `${id}--${viewport.name}--expanded`;
      await page.screenshot({ path: path.join(outDir, `${expandedStem}.png`), fullPage: false });
      await writeFile(path.join(outDir, `${expandedStem}.json`), JSON.stringify({ id, viewport, geometry: { item: await page.evaluate(rect, '.statebar-reminder'), list: await page.evaluate(rect, '.reminder-list'), composer: await page.evaluate(rect, '#input-area') } }, null, 2));
      await list.getByRole('button', { name: 'Show full text' }).click();
      assert.doesNotMatch(await list.locator('.reminder-card p').getAttribute('class'), /clamped/, 'in-row toggle reveals full text');
      await page.screenshot({ path: path.join(outDir, `${id}--${viewport.name}--full-text.png`), fullPage: false });
      await closeReminders(page, viewport);
      journey.push(`${id}: compact item → refresh keeps it closed → open shows full text and correct actions → refresh keeps it open → close`);
      return true;
    } else if (id === 'retry-mutation-rejection') {
      await wakeItem(page).waitFor({ state: 'visible' });
      const list = await openReminders(page, viewport);
      await page.getByText('Deadline reached').waitFor({ state: 'visible' });
      await page.evaluate(() => window.dispatchEvent(new Event('focus')));
      await retry.waitFor({ state: 'visible' });
      await page.getByText('Deadline reached').waitFor({ state: 'visible' });
      await page.screenshot({ path: path.join(outDir, `${id}--${viewport.name}--loaded-stale.png`), fullPage: false });
      await retry.focus();
      assert.equal(await page.evaluate(() => document.activeElement?.textContent?.trim()), 'Retry reminders');
      await page.screenshot({ path: path.join(outDir, `${id}--${viewport.name}--retry-focused.png`), fullPage: false });
      await retry.press('Enter');
      await page.locator('.reminders-fetch-status').waitFor({ state: 'hidden' });
      const beforeConflictRequests = await requestCount(page);
      await list.getByRole('button', { name: 'Cancel reminder' }).click();
      await page.getByRole('alert').filter({ hasText: 'This reminder changed. Review its current time before trying again.' }).waitFor({ state: 'visible' });
      await page.getByText('Check the release candidate — revised on server').waitFor({ state: 'visible' });
      const conflictEvidence = await page.evaluate(() => ({
        requests: Number(document.documentElement.dataset['productConversationFixtureReminderRequests']),
        mutations: Number(document.documentElement.dataset['productConversationFixtureReminderMutations']),
      }));
      assert.ok(conflictEvidence.requests > beforeConflictRequests, '409 must refresh the changed server record');
      assert.equal(conflictEvidence.mutations, 1, '409 must not replay the rejected mutation');
      await page.screenshot({ path: path.join(outDir, `${id}--${viewport.name}--mutation-conflict.png`), fullPage: false });
      await list.getByRole('button', { name: 'Cancel reminder' }).click();
      await page.getByText('Check the release candidate — revised on server').waitFor({ state: 'hidden' });
      await page.waitForFunction(() => document.documentElement.dataset['productConversationFixtureReminderServedRevision'] === '6');
      const retriedMutation = await page.evaluate(() => ({
        revision: Number(document.documentElement.dataset['productConversationFixtureLastReminderRevision']),
        mutations: Number(document.documentElement.dataset['productConversationFixtureReminderMutations']),
        outcome: document.documentElement.dataset['productConversationFixtureReminderMutation'],
        acceptedRevision: Number(document.documentElement.dataset['productConversationFixtureReminderAcceptedRevision']),
      }));
      assert.deepEqual(retriedMutation, { revision: 5, mutations: 2, outcome: 'accepted', acceptedRevision: 6 }, 'explicit user retry must use the fresh revision and advance it');
      assert.equal(await wakeLabel(page, viewport), '1 due', 'cancelling the only scheduled reminder leaves the due indicator');
      journey.push('loaded → focus refresh failure → keyboard retry → 409 alert → server row refetched without replay → explicit retry at revision 5 succeeds');
    }

    const evidence = await page.evaluate(() => {
      const selectors = ['.statebar-reminder', '.reminder-list', '.reminder-card', '.reminders-fetch-status', '#input-area'];
      const geometry = Object.fromEntries(selectors.map((selector) => {
        const bounds = document.querySelector(selector)?.getBoundingClientRect();
        return [selector, bounds ? { x: bounds.x, y: bounds.y, width: bounds.width, height: bounds.height, bottom: bounds.bottom } : null];
      }));
      return {
        geometry,
        document: { width: document.documentElement.clientWidth, height: document.documentElement.clientHeight, scrollWidth: document.documentElement.scrollWidth },
        accessibility: {
          landmarks: [...document.querySelectorAll('main, section[aria-label], [role="region"], [role="dialog"]')].map((node) => ({ role: node.getAttribute('role') ?? node.tagName.toLowerCase(), name: node.getAttribute('aria-label') })),
          buttons: [...document.querySelectorAll('button')].map((button) => ({ name: button.innerText.trim(), disabled: button.disabled })),
          liveRegions: [...document.querySelectorAll('[aria-live]')].map((node) => ({ politeness: node.getAttribute('aria-live'), text: node.textContent?.trim() })),
        },
        focus: { tag: document.activeElement?.tagName ?? null, name: document.activeElement?.textContent?.trim() ?? null },
      };
    });
    assert.ok(evidence.geometry['.reminder-list']?.height > 0, `${id}: reminder list geometry missing`);
    assert.ok(evidence.document.scrollWidth <= evidence.document.width + 1, `${id}/${viewport.name}: horizontal overflow`);
    assert.ok(evidence.accessibility.landmarks.some((landmark) => landmark.name === 'Reminders'), `${id}: reminders landmark missing`);
    assert.ok(evidence.accessibility.liveRegions.some((region) => region.politeness === 'polite'), `${id}: fetch-status live region missing`);
    const stem = `${id}--${viewport.name}`;
    await page.screenshot({ path: path.join(outDir, `${stem}.png`), fullPage: false });
    await writeFile(path.join(outDir, `${stem}.json`), JSON.stringify({ id, viewport, journey, ...evidence }, null, 2));
    return true;
  },
});
