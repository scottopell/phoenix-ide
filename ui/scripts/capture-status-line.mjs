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
      return {
        elapsed: fullyVisible(first('.state-text__elapsed')),
        elapsedText: first('.state-text__elapsed')?.textContent ?? null,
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
    if (!COUNTERLESS.has(id)) {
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
      assert.equal(geometry.files, true, message);
    } else {
      assert.equal(geometry.details, true, message);
      if (COUNTERLESS.has(id)) assert.ok(geometry.popoverBottom !== null && geometry.popoverBottom <= geometry.composerTop, message);
      if (!id.startsWith('coordinator')) {
        assert.equal(geometry.badge, true, message);
        assert.equal(geometry.selector, true, message);
      }
    }
    return true;
  },
});
