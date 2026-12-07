import assert from 'node:assert/strict';
import { buildLadleStoryUrl, runSurfaceCapture } from './capture-ladle-surface.mjs';

const sizes = [
  { name: 'compact-390x844', width: 390, height: 844, hasTouch: true, isMobile: true },
  { name: 'compact-1024x768', width: 1024, height: 768 },
  { name: 'desktop-narrow-1100x800', width: 1100, height: 800 },
  { name: 'desktop-wide-1600x1000', width: 1600, height: 1000 },
];
const base = process.env.LADLE_URL ?? `http://127.0.0.1:${process.env.LADLE_PORT ?? 61123}`;
const COUNTERLESS = new Set(['idle-details', 'idle-details-tall-composer', 'coordinator-details']);

runSurfaceCapture({
  surface: 'status-line',
  readyAttribute: 'data-status-line-fixture-ready',
  outDir: process.env.STATUS_LINE_QA_OUT ?? 'qa-artifacts/status-line',
  viewportMatrix: ['light', 'dark'].flatMap((theme) => sizes.map((size) => ({ ...size, name: `${size.name}-${theme}` }))),
  urlForStory: ({ storyKey, viewport }) => buildLadleStoryUrl(base, storyKey, { theme: viewport.name.split('-').at(-1) }),
  captureStory: async ({ page, id, outDir, viewport }) => {
    const label = `${id}/${viewport.name}`;
    await page.screenshot({ path: `${outDir}/${id}--${viewport.name}.png` });
    const compact = viewport.width <= 1024;
    const coordinator = id.startsWith('coordinator');
    const geometry = await page.evaluate(() => {
      // Visible fraction after intersecting with every clipping ancestor.
      const fullyVisible = (element) => {
        if (!element) return null;
        const rect = element.getBoundingClientRect();
        const box = { left: 0, right: innerWidth, top: 0, bottom: innerHeight };
        for (let node = element.parentElement; node; node = node.parentElement) {
          const style = getComputedStyle(node);
          if (style.overflowX === 'visible') continue;
          const clip = node.getBoundingClientRect();
          box.left = Math.max(box.left, clip.left);
          box.right = Math.min(box.right, clip.right);
        }
        return rect.width > 0 && rect.left >= box.left - 0.5 && rect.right <= box.right + 0.5;
      };
      const first = (selector) => document.querySelector(selector);
      const name = first('.statebar-mobile-slug .slug-text');
      const status = first('.statebar-mobile-status')?.getBoundingClientRect();
      const reminder = first('.statebar-reminder--glyph');
      const alarm = reminder?.getBoundingClientRect();
      return {
        elapsed: fullyVisible(first('.state-text__elapsed')),
        elapsedText: first('.state-text__elapsed')?.textContent ?? null,
        coordinatorNameFits: Boolean(name && name.scrollWidth === name.clientWidth),
        reminderOnStatusRow: Boolean(status && alarm && alarm.top < status.bottom && alarm.bottom > status.top),
        reminderText: reminder?.textContent ?? null,
        reason: first('.state-text__reason')?.textContent ?? null,
        wakeTextVisible: Boolean(reminder?.querySelector('span')?.getClientRects().length),
        context: fullyVisible(first('.context-readout') ?? first('.context-indicator')),
        reminder: fullyVisible(first('.statebar-reminder')),
        badge: fullyVisible(first('#state-bar-left .pr-badge')),
        selector: fullyVisible(first('#state-bar-left .active-pr-selector-trigger')),
        details: fullyVisible(first('.statebar-conversation-extension-toggle')),
        chevron: fullyVisible(first('.statebar-chevron')),
        files: fullyVisible(first('.statebar-files-btn')),
        popoverBottom: first('.statebar-conversation-extension-details:not([hidden])')?.getBoundingClientRect().bottom ?? null,
        composerTop: first('#input-area')?.getBoundingClientRect().top ?? null,
        overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    });
    const message = `${label}: ${JSON.stringify(geometry)}`;
    assert.ok(geometry.overflow <= 1, message);
    if (!COUNTERLESS.has(id) && !(compact && id === 'reconnecting')) {
      assert.match(geometry.elapsedText ?? '', /^1\ds$/, message);
      assert.equal(geometry.elapsed, true, message);
    }
    const expanded = compact && COUNTERLESS.has(id);
    if (!expanded) {
      assert.equal(geometry.context, true, message);
      assert.equal(geometry.reminder, true, message);
    }
    if (compact) {
      assert.equal(geometry.chevron, true, message);
      assert.equal(geometry.files, coordinator ? null : true, message);
      assert.ok(geometry.reason === null || geometry.reason.length <= 14, message);
      if (viewport.width <= 600) assert.equal(geometry.wakeTextVisible, false, message);
      if (id === 'reconnecting') {
        assert.equal(geometry.reason, 'reconnecting', message);
        assert.equal(geometry.elapsed, null, message);
      }
      if (id === 'coordinator-working') {
        assert.equal(geometry.coordinatorNameFits, true, message);
        assert.equal(geometry.reminderOnStatusRow, true, message);
        assert.equal(geometry.reminderText, '', message);
      }
    } else {
      assert.equal(geometry.details, true, message);
      if (COUNTERLESS.has(id)) assert.ok(geometry.popoverBottom !== null && geometry.popoverBottom <= geometry.composerTop, message);
      if (!coordinator) {
        assert.equal(geometry.badge, true, message);
        assert.equal(geometry.selector, true, message);
      }
    }
    if (viewport.isMobile) {
      // The widest row: long elapsed and a next-day wake.
      for (const width of [320, 360, 390]) {
        await page.setViewportSize({ width, height: viewport.height });
        const row = await page.evaluate((stressReason) => {
          const elapsed = document.querySelector('.statebar-mobile-status .state-text__elapsed');
          if (elapsed) elapsed.textContent = '12m 34s';
          const wake = document.querySelector('.statebar-mobile-primary .statebar-reminder--glyph > span');
          if (wake) wake.textContent = 'Mon 00:33 UTC';
          const primary = document.querySelector('.statebar-mobile-primary');
          const reason = primary.querySelector('.state-text__reason');
          if (elapsed && stressReason) reason.textContent = 'needs approval';
          return {
            width: innerWidth,
            row: primary.scrollWidth - primary.clientWidth,
            page: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            chevronInside: document.querySelector('.statebar-chevron').getBoundingClientRect().right <= innerWidth,
            reasonFits: !elapsed || reason.scrollWidth <= reason.clientWidth,
            elapsedFits: !elapsed || elapsed.getBoundingClientRect().right <=
              primary.querySelector('.statebar-mobile-status').getBoundingClientRect().right + 1,
          };
        }, id === 'working');
        assert.ok(row.row <= 0 && row.page <= 0 && row.chevronInside && row.reasonFits && row.elapsedFits, `${label}: ${JSON.stringify(row)}`);
        if (width < 390 && id === 'working') await page.screenshot({ path: `${outDir}/${id}--widest-row-${width}--${viewport.name.split('-').at(-1)}.png` });
      }
    }
    if (compact && (id === 'reconnecting' || id === 'working-retry')) {
      await page.locator('.statebar-chevron').click();
      const activity = await page.getByRole('region', { name: 'Runtime and context' }).innerText();
      assert.match(activity, id === 'reconnecting' ? /reconnecting \(2\).*last: awaiting LLM response/ : /retry 2\/5 after rate limit/);
    }
    if (compact && coordinator) {
      if (!expanded) await page.locator('.statebar-reminder--glyph').click();
      const drawer = page.locator('.statebar-mobile-details');
      assert.equal(await drawer.getByRole('button', { name: 'Browse project files' }).isVisible(), true, message);
      assert.match(await drawer.getByRole('region', { name: 'Reminders' }).innerText(), /next wake/, message);
      if (!expanded) await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--drawer.png` });
    }
    if (!compact && viewport.width < 1280 && !coordinator) {
      // A 745px pane: the narrowest desktop window beside a 280px sidebar.
      await page.setViewportSize({ width: 1025, height: viewport.height });
      const narrow = await page.evaluate(() => {
        const box = (selector) => document.querySelector(selector)?.getBoundingClientRect() ?? null;
        const left = box('#state-bar-left');
        const selector = box('#state-bar-left .active-pr-selector-trigger');
        return {
          selectorInside: !!selector && selector.width > 0 && selector.right <= left.right + 0.5,
          detailsInside: box('.statebar-conversation-extension-toggle').right <= innerWidth,
          reason: box('#state-text .state-text__reason')?.width ?? 0,
        };
      });
      assert.ok(narrow.selectorInside && narrow.detailsInside && narrow.reason > 30, `${label}: ${JSON.stringify(narrow)}`);
      await page.screenshot({ path: `${outDir}/${id}--narrow-pane-745--${viewport.name.split('-').at(-1)}.png` });
    }
    return true;
  },
});
