import { writeFile } from 'node:fs/promises';
import path from 'node:path';
import { runSurfaceCapture } from './capture-ladle-surface.mjs';

// Captures the conversation-management tool-result scenarios at desktop and
// phone widths and fails on horizontal overflow, in the always-visible cards
// and again with every disclosure open and every compact card expanded.
async function overflowReport(page) {
  return page.evaluate(() => {
    const clientWidth = document.documentElement.clientWidth;
    const offenders = Array.from(document.querySelectorAll('body *'))
      .filter((el) => {
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.right > clientWidth + 1 && !el.closest('[data-allow-overflow]');
      })
      .slice(0, 12)
      .map((el) => `${el.tagName.toLowerCase()}.${String(el.className).slice(0, 60)}`);
    const cards = Array.from(document.querySelectorAll('.cmt-card, .coordinator-result-card, .compact-tool-card'))
      .filter((el) => el.scrollWidth > el.clientWidth + 1)
      .map((el) => `${el.tagName.toLowerCase()}.${String(el.className).slice(0, 60)}`);
    return { clientWidth, scrollWidth: document.documentElement.scrollWidth, offenders, cards };
  });
}

async function captureCoordinatorManagement({ page, id, outDir, viewport }) {
  const stem = `${id}-${viewport.name}`;
  if (id.endsWith('-compact')) {
    const buttons = page.locator('.compact-tool-card-expand');
    const count = await buttons.count();
    if (count < 20) throw new Error(`expected compact cards for every call, found ${count}`);
  }
  const closed = await overflowReport(page);
  await page.screenshot({ path: path.join(outDir, `${stem}--closed.png`), fullPage: true });

  if (id.endsWith('-compact')) {
    for (const toolId of ['cm-inspect-remote', 'cm-send-remote', 'cm-decide-changes', 'cm-list-remote']) {
      await page.locator(`[data-tool-id="${toolId}"] .compact-tool-card-expand`).first().click();
      await page.locator('.compact-tool-selected-detail [data-coordinator-tool]').first().waitFor({ state: 'visible' });
      await page.evaluate(() => document.querySelectorAll('.compact-tool-selected-detail details').forEach((node) => { node.open = true; }));
      const expanded = await overflowReport(page);
      await page.screenshot({ path: path.join(outDir, `${stem}--${toolId}.png`), fullPage: true });
      await writeFile(path.join(outDir, `${stem}--${toolId}.overflow.json`), `${JSON.stringify(expanded, null, 2)}\n`);
      if (expanded.scrollWidth > expanded.clientWidth || expanded.offenders.length || expanded.cards.length) {
        throw new Error(`overflow in ${id} ${viewport.name} ${toolId}: ${JSON.stringify(expanded)}`);
      }
      await page.locator('.compact-tool-selected-detail .compact-tool-detail-collapse').click();
    }
  } else {
    await page.evaluate(() => document.querySelectorAll('details').forEach((node) => { node.open = true; }));
  }
  const opened = await overflowReport(page);
  if (!id.endsWith('-compact')) await page.screenshot({ path: path.join(outDir, `${stem}--open.png`), fullPage: true });
  await writeFile(path.join(outDir, `${stem}.overflow.json`), `${JSON.stringify({ closed, opened }, null, 2)}\n`);
  for (const [label, report] of [['closed', closed], ['opened', opened]]) {
    if (report.scrollWidth > report.clientWidth || report.offenders.length || report.cards.length) {
      throw new Error(`horizontal overflow in ${id} ${viewport.name} (${label}): ${JSON.stringify(report)}`);
    }
  }
  return true;
}

process.env.CAPTURE_STORIES ??= 'coordinator-management-full,coordinator-management-compact';

runSurfaceCapture({
  surface: 'tool-results',
  readyAttribute: 'data-tool-results-fixture-ready',
  outDir: process.env.COORDINATOR_MANAGEMENT_QA_OUT ?? 'qa-artifacts/coordinator-management',
  captureStory: captureCoordinatorManagement,
  viewportMatrix: [
    { name: 'desktop', width: 1440, height: 900 },
    { name: 'phone', width: 390, height: 844, hasTouch: true, isMobile: true },
  ],
});
