// Real-mouse checks of the desktop annotation margin (REQ-PF-019). Run against a
// running Ladle: LADLE_URL=… PLAYWRIGHT_BROWSER=chromium|webkit node scripts/verify-annotation-margin.mjs
import { chromium, webkit } from 'playwright';
import process from 'node:process';
import { buildLadleStoryUrl } from './capture-ladle-surface.mjs';

const base = process.env.LADLE_URL ?? 'http://127.0.0.1:61123/';
const engine = process.env.PLAYWRIGHT_BROWSER === 'webkit' ? webkit : chromium;
const only = process.env.VERIFY_ONLY;
const browser = await engine.launch();
let failures = 0;

async function openStory(story, { width, height, pane }) {
  const page = await browser.newPage({ viewport: { width, height } });
  await page.goto(buildLadleStoryUrl(base, story, { fixtureTheme: 'dark' }));
  await page.waitForSelector('[data-product-conversation-fixture-ready]');
  if (pane) await page.evaluate(value => { document.querySelector('[data-product-conversation-fixture]').style.width = `${value}px`; }, pane);
  await page.waitForSelector('.conversation-margin-slot', { state: 'attached' });
  await page.waitForTimeout(600);
  return page;
}

async function open(state, { width = 1600, height = 1000, pane } = {}) {
  const page = await browser.newPage({ viewport: { width, height } });
  const errors = [];
  page.on('pageerror', error => errors.push(String(error)));
  page.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  const url = buildLadleStoryUrl(base, `annotations--${state}`, { fixtureTheme: 'dark', fixtureOverlays: '1', ...(pane ? { fixturePaneWidth: String(pane) } : {}) });
  await page.goto(url);
  await page.waitForSelector(`html[data-annotation-design-ready="${state}"]`, { state: 'attached', timeout: 20_000 });
  page.errors = errors;
  return page;
}
async function check(name, run) {
  if (only && !name.includes(only)) return;
  try { await run(); console.log(`✓ ${name}`); } catch (error) { failures += 1; console.log(`✗ ${name}\n    ${error.message.split('\n').slice(0, 4).join('\n    ')}`); }
}
const assert = (condition, detail) => { if (!condition) throw new Error(typeof detail === 'string' ? detail : JSON.stringify(detail)); };
const settle = page => page.evaluate(async () => { for (let i = 0; i < 12; i++) await new Promise(requestAnimationFrame); });
const center = async locator => { const box = await locator.boundingBox(); return [box.x + box.width / 2, box.y + box.height / 2]; };
const items = page => page.locator('.annotation-margin-item');
const kind = page => page.evaluate(() => document.querySelector('[data-conversation-margin]')?.dataset.conversationMargin ?? null);
const focusName = page => page.evaluate(() => document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.className);
const chipText = page => page.locator('.draft-annotation-chip').textContent();
const metrics = page => page.evaluate(() => {
  const messages = document.querySelector('#messages');
  const inner = messages.querySelector('.virtual-transcript__inner').getBoundingClientRect();
  return { scroll: messages.scrollHeight, inner: inner.height, horizontal: messages.scrollWidth - messages.clientWidth, top: messages.scrollTop, client: messages.clientHeight };
});
const rows = page => page.evaluate(() => [...document.querySelectorAll('.virtual-transcript__row')].map(row => {
  const content = row.querySelector('[data-inline-reaction-message], .message') ?? row.firstElementChild;
  const box = content?.getBoundingClientRect();
  return [row.dataset.virtualKey, Math.round(box?.left ?? 0), Math.round((box?.top ?? 0) * 2) / 2, Math.round(box?.width ?? 0), Math.round((box?.height ?? 0) * 2) / 2].join(' ');
}));
/** Client box of the first line of a phrase in the last answer. */
const phrase = (page, text) => page.evaluate(needle => {
  const walker = document.createTreeWalker(document.querySelector('[data-inline-reaction-message="reaction-answer"]'), NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const at = node.data.indexOf(needle);
    if (at < 0) continue;
    const range = document.createRange(); range.setStart(node, at); range.setEnd(node, at + needle.length);
    const box = range.getClientRects()[0];
    return { x: box.left, y: box.top + box.height / 2, right: box.right, top: box.top };
  }
  return null;
}, text);
const clearSelection = async page => {
  const dismiss = page.locator('.reaction-pill').getByRole('button', { name: 'Dismiss reaction' });
  if (await dismiss.count()) await dismiss.click();
  await page.evaluate(() => getSelection().removeAllRanges());
  await settle(page);
};
async function drag(page, from, to, hold = () => {}) {
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move((from.x + to.x) / 2, (from.y + to.y) / 2, { steps: 4 });
  await page.mouse.move(to.x, to.y, { steps: 6 });
  await settle(page);
  await hold();
  await page.mouse.up();
  await settle(page);
  return page.evaluate(() => getSelection().toString());
}
async function annotate(page, text, body) {
  const at = await phrase(page, text);
  await drag(page, { x: at.x + 1, y: at.y }, { x: at.right - 1, y: at.y });
  await page.locator('[aria-label="Your reaction"]').fill(body);
  await page.locator('.reaction-pill').getByRole('button', { name: 'Add to message' }).click();
  await settle(page);
}
/** Largest distance between a placed item and its passage's first line, for items nothing displaces. */
const misalignment = page => page.evaluate(() => {
  const tops = [...CSS.highlights.get('phoenix-pending-annotations')].map(range => [...range.getClientRects()].find(rect => rect.height > 0)?.top).filter(top => top !== undefined);
  return Math.max(...[...document.querySelectorAll('.annotation-margin-item')].map(item => {
    const top = item.getBoundingClientRect().top;
    return Math.min(...tops.map(passage => Math.abs(passage - top)));
  }));
});
const emit = (page, type, data) => page.evaluate(detail => window.dispatchEvent(new CustomEvent('product-conversation-fixture-stream-event', { detail })), { type, data });
const tail = page => page.evaluate(() => { const m = document.querySelector('#messages'); m.scrollTop = m.scrollHeight; });

const LAYOUTS = [['cards', { width: 1600, height: 1000 }], ['gutter', { width: 1100, height: 800 }]];

for (const [margin, size] of LAYOUTS) {
  await check(`${margin}: a click activates the item and closing returns to it`, async () => {
    const page = await open('06-several-annotations', size);
    assert(await kind(page) === margin, await kind(page));
    const item = items(page).nth(1);
    const name = await item.getAttribute('aria-label');
    await page.mouse.click(...await center(item));
    if (margin === 'gutter') {
      await page.locator('.annotation-popover').waitFor();
      assert(await focusName(page) === 'Edit annotation 2', await focusName(page));
      await page.mouse.click(...await center(page.locator('.annotation-popover-row').first()));
    }
    await page.locator('.annotation-editor[open]').waitFor();
    await page.getByRole('button', { name: 'Done' }).click();
    await settle(page);
    assert(await focusName(page) === name, await focusName(page));
    assert(!page.errors.length, page.errors);
    await page.close();
  });

  await check(`${margin}: a drag released over an item, its margin and empty margin stays annotatable`, async () => {
    const page = await open('06-several-annotations', size);
    const item = await items(page).nth(0).boundingBox();
    const second = await items(page).nth(1).boundingBox();
    const first = await phrase(page, 'state patterns');
    const later = await phrase(page, 'should always');
    const empty = await phrase(page, 'Retain the');
    const x = item.x + item.width / 2;
    for (const [label, from, to, start] of [
      ['item on the same line', first, { x, y: first.y }, 'state patterns'],
      ['item two paragraphs on', first, { x, y: later.y }, 'state patterns'],
      ['item, from below', { x: (await phrase(page, 'completion arrives')).x, y: later.y }, { x, y: second.y + 9 }, 'completion arrives'],
      ['empty margin', { ...empty }, { x, y: empty.y }, 'Retain the'],
      ['the edge beside the scrollbar', first, { x: item.x + item.width - 2, y: first.y }, 'state patterns'],
    ]) {
      await clearSelection(page);
      const text = await drag(page, { x: from.x + 1, y: from.y }, to);
      assert(text.replace(/\s+/g, ' ').startsWith(start) && text.length < 600, { label, text: text.slice(0, 120) });
      const line = await page.evaluate(() => getSelection().getRangeAt(0).endContainer.parentElement?.closest('.agent-text-block') !== null);
      assert(line, { label, what: 'the selection left the message' });
      const far = await page.evaluate(() => {
        const { focusNode, focusOffset } = getSelection();
        const range = document.createRange();
        // A collapsed range has no box in WebKit, so take the character beside the focus.
        if (focusNode.nodeType === Node.TEXT_NODE && focusOffset > 0) { range.setStart(focusNode, focusOffset - 1); range.setEnd(focusNode, focusOffset); }
        else if (focusNode.nodeType === Node.TEXT_NODE) { range.setStart(focusNode, 0); range.setEnd(focusNode, 1); }
        else range.selectNode(focusNode.childNodes[Math.max(0, focusOffset - 1)] ?? focusNode);
        const box = [...range.getClientRects()].filter(rect => rect.height > 0).at(-1);
        return box ? { top: box.top, bottom: box.bottom } : null;
      });
      assert(far && far.top - 6 <= to.y && far.bottom + 6 >= to.y, { label, far, y: to.y, text: text.slice(0, 60) });
      await page.locator('.reaction-pill').waitFor({ state: 'visible', timeout: 3000 });
      const inert = await page.evaluate(() => getComputedStyle(document.querySelector('.annotation-margin-item')).pointerEvents);
      assert(inert === 'auto', { label, inert });
    }
    await clearSelection(page);
    await page.close();
  });

  await check(`${margin}: a drag begun on an item selects nothing`, async () => {
    const page = await open('06-several-annotations', size);
    const [x, y] = await center(items(page).nth(0));
    const prose = await phrase(page, 'feed the same');
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(prose.x, prose.y + 40, { steps: 8 });
    await settle(page);
    const held = await page.evaluate(() => getSelection().toString());
    await page.mouse.up();
    assert(held === '' && await page.evaluate(() => getSelection().toString()) === '', held.slice(0, 80));
    assert(await page.evaluate(() => document.querySelector('.conversation-panes').dataset.press) === undefined, 'press not released');
    await page.close();
  });

  await check(`${margin}: targets are 44px, uncovered, and add no horizontal scroll or extent`, async () => {
    const page = await open('17-dense-end', size);
    const boxes = await items(page).evaluateAll(list => list.map(item => item.getBoundingClientRect().toJSON()));
    const bounds = await page.locator('#messages').boundingBox();
    assert(boxes.length > 0 && boxes.every(box => box.width >= 44 && box.height >= 44), boxes);
    boxes.slice(1).forEach((box, index) => assert(box.top >= boxes[index].bottom + 7.9, { box, previous: boxes[index] }));
    const before = await metrics(page);
    assert(before.horizontal === 0 && Math.abs(before.scroll - before.inner) < 1, before);
    for (const box of boxes.filter(box => box.top > bounds.y && box.bottom < bounds.y + bounds.height)) {
      for (const x of [box.left + 1, box.right - 1]) for (const y of [box.top + 1, box.bottom - 1]) {
        const hit = await page.evaluate(([px, py]) => document.elementFromPoint(px, py)?.closest('.annotation-margin-item') !== null, [x, y]);
        assert(hit, { x, y, box });
      }
    }
    await page.close();
  });

  await check(`${margin}: the tail stays pinned while streaming, and items stay aligned`, async () => {
    const page = await open('06-several-annotations', size);
    await tail(page);
    await settle(page);
    await page.mouse.move(...await center(page.locator('#messages')));
    await page.mouse.wheel(0, 2000);
    await page.waitForTimeout(400);
    await page.evaluate(() => window.dispatchEvent(new CustomEvent('product-conversation-fixture-phase', { detail: { type: 'llm_requesting', attempt: 1 } })));
    await settle(page);
    const start = await metrics(page);
    for (let chunk = 0; chunk < 25; chunk++) {
      await emit(page, 'token', { request_id: 'fixture-request', text: `Streaming paragraph ${chunk} with enough words to fill some of a line.\n\n` });
      await page.waitForTimeout(30);
      const now = await metrics(page);
      if (chunk % 5 === 4) { await settle(page); const settled = await metrics(page); assert(settled.scroll - settled.client - settled.top <= 2, { chunk, now, settled }); }
    }
    await settle(page);
    const end = await metrics(page);
    assert(end.scroll > start.scroll + 300, { what: 'nothing streamed', start, end });
    assert(Math.abs(end.scroll - end.inner) < 1, end);
    await page.close();
  });

  await check(`${margin}: aligned within 1px after resize, content above expanding, and scrolling away and back`, async () => {
    const page = await open('06-several-annotations', size);
    assert(await misalignment(page) <= 1, await misalignment(page));
    await page.setViewportSize({ width: size.width + 60, height: size.height - 80 });
    await page.waitForTimeout(300);
    assert(await misalignment(page) <= 1, { resize: await misalignment(page) });
    await page.evaluate(() => {
      const block = document.querySelector('[data-inline-reaction-message="reaction-answer"] .agent-text-block');
      const spacer = document.createElement('div'); spacer.style.height = '217px'; block.parentElement.insertBefore(spacer, block);
    });
    await page.waitForTimeout(300);
    assert(await misalignment(page) <= 1, { expanded: await misalignment(page) });
    await page.evaluate(() => { document.querySelector('#messages').scrollTop = 0; });
    await page.waitForTimeout(400);
    const away = await items(page).count();
    await tail(page);
    await page.waitForTimeout(400);
    await tail(page);
    await page.waitForTimeout(400);
    assert(away === 0 && await items(page).count() === 3, { away, back: await items(page).count() });
    assert(await misalignment(page) <= 1, { back: await misalignment(page) });
    await page.close();
  });

  await check(`${margin}: first add, last remove and send move no row`, async () => {
    const page = await open('01-empty', size);
    const before = await rows(page);
    const top = (await metrics(page)).top;
    await annotate(page, 'state patterns', 'First note');
    assert(await items(page).count() === 1, 'no item');
    const added = await rows(page);
    const changed = (a, b) => a.map((row, index) => [row, b[index]]).filter(([x, y]) => x !== y);
    assert((await metrics(page)).top === top && changed(before, added).length === 0, { added: changed(before, added).slice(0, 2), top, now: (await metrics(page)).top });
    assert(await page.evaluate(() => !document.activeElement?.classList.contains('annotation-margin-item')), 'adding focused the item');
    await page.mouse.click(...await center(items(page).first()));
    if (margin === 'gutter') await page.locator('.annotation-popover-row').first().click();
    await page.getByRole('button', { name: 'Delete annotation' }).click();
    await settle(page);
    assert(await items(page).count() === 0 && await page.locator('.draft-annotation-chip').count() === 0, 'not removed');
    assert((await metrics(page)).top === top && changed(before, await rows(page)).length === 0, { removed: changed(before, await rows(page)).slice(0, 2) });
    assert(await page.evaluate(() => CSS.highlights.get('phoenix-pending-annotations').size) === 0, 'highlight left behind');
    await annotate(page, 'state patterns', 'Second note');
    const widths = list => JSON.stringify(list.map(row => [row.split(' ')[0], row.split(' ')[3]]));
    const beforeSend = widths(before);
    await page.getByRole('button', { name: 'Send message' }).click();
    await page.waitForFunction(() => !document.querySelector('.annotation-margin-item'));
    await settle(page);
    const sent = widths((await rows(page)).filter(row => before.some(old => old.split(' ')[0] === row.split(' ')[0])));
    assert(sent === beforeSend, { sent, beforeSend });
    await page.close();
  });

  await check(`${margin}: notes on unmounted rows and unloaded history are counted and reachable`, async () => {
    const page = await open('01-empty', size);
    await annotate(page, 'state patterns', 'Far note');
    assert(await chipText(page) === '1 note attached', await chipText(page));
    await page.evaluate(() => { document.querySelector('#messages').scrollTop = 0; });
    await page.waitForFunction(() => document.querySelector('.draft-annotation-chip').textContent === '1 note attached · 1 out of view');
    await page.waitForFunction(() => !document.querySelector('[data-inline-reaction-message="reaction-answer"]'));
    await settle(page);
    assert(await items(page).count() === 0, 'item for an unmounted row');
    await page.locator('.draft-annotation-chip').click();
    await page.getByRole('button', { name: 'Show annotation 1 in conversation' }).click();
    await page.waitForFunction(() => !document.querySelector('dialog[open]') && document.querySelector('.draft-annotation-chip').textContent === '1 note attached');
    await settle(page);
    assert(await items(page).count() === 1 && await focusName(page) === 'draft-annotation-chip', await focusName(page));
    const emphasized = await page.evaluate(() => [...CSS.highlights.get('phoenix-focused-annotation')].map(String));
    assert(emphasized.join() === 'state patterns', emphasized);
    await page.close();
    const unloaded = await open('18-unrendered', size);
    assert(await chipText(unloaded) === '3 notes attached · 2 out of view', await chipText(unloaded));
    await unloaded.locator('.draft-annotation-chip').click();
    await unloaded.getByRole('button', { name: 'Show annotation 3 in conversation' }).click();
    await unloaded.getByText('Your annotation is retained.').waitFor({ timeout: 15_000 });
    assert(await unloaded.locator('.annotation-sheet[open]').count() === 1, 'a miss closed the sheet');
    await unloaded.close();
  });

  await check(`${margin}: rest, hover and focus styling`, async () => {
    const page = await open('06-several-annotations', size);
    const look = () => page.evaluate(() => [...document.querySelectorAll('.annotation-margin-item, .draft-annotation-chip, .annotation-source-marker')].map(element => {
      const style = getComputedStyle(element);
      return [style.borderTopWidth, style.backgroundColor, style.boxShadow, style.opacity, style.backgroundImage].join('|');
    }));
    assert((await look()).every(text => text === '0px|rgba(0, 0, 0, 0)|none|1|none'), await look());
    for (const theme of ['dark', 'light']) {
      await page.evaluate(name => { document.documentElement.dataset.theme = name; }, theme);
      await page.waitForTimeout(300);
      const contrast = await page.evaluate(() => {
        const channel = value => { const c = value / 255; return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; };
        const luminance = ([r, g, b]) => 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
        const parse = color => color.match(/[\d.]+/g).map(Number);
        const background = element => { for (let node = element; node; node = node.parentElement) { const rgb = parse(getComputedStyle(node).backgroundColor); if (rgb.length < 4 || rgb[3] === 1) return rgb; } return [255, 255, 255]; };
        return [...document.querySelectorAll('.annotation-margin-item, .draft-annotation-chip')].map(element => {
          const [a, b] = [luminance(parse(getComputedStyle(element).color)), luminance(background(element))].sort((x, y) => y - x);
          return (a + 0.05) / (b + 0.05);
        });
      });
      assert(contrast.every(value => value >= 4.5), { theme, contrast });
    }
    const number = () => page.evaluate(() => [...CSS.highlights.get('phoenix-focused-annotation')].map(range => range.toString().slice(0, 14)));
    await page.mouse.move(...await center(items(page).nth(1)));
    await settle(page);
    assert((await number()).join() === 'The same input', await number());
    await page.mouse.move(400, 20);
    await settle(page);
    assert((await number()).length === 0, await number());
    await page.close();
  });

  await check(`${margin}: Tab reaches the items after the transcript and before the chip, in passage order`, async () => {
    const page = await open('06-several-annotations', size);
    const order = await page.evaluate(() => {
      const list = [...document.querySelectorAll('.conversation-rail [role="button"], #messages, .virtual-transcript__row button, .annotation-margin-item, .draft-annotation-chip, #message-input')];
      return list.map(element => element.matches('.annotation-margin-item') ? element.getAttribute('aria-label') : element.id || element.classList[0]);
    });
    const first = order.findIndex(name => /nnotation/.test(name) && /\d/.test(name));
    assert(order[first - 1] !== 'draft-annotation-chip' && order.slice(first, first + 4).at(-1) === 'draft-annotation-chip', order.slice(first - 1, first + 5));
    assert(order.indexOf('messages') < first && order.slice(first, first + 3).every((name, index) => name.endsWith(String(index + 1))), order.slice(first, first + 3));
    assert(await page.locator('.annotation-margin-item[tabindex]').count() === 0, 'roving tabindex');
    await page.close();
  });

  await check(`${margin}: Find matches only transcript text`, async () => {
    const page = await open('06-several-annotations', size);
    await page.evaluate(() => document.activeElement?.blur());
    await page.keyboard.press(process.platform === 'darwin' ? 'Meta+f' : 'Control+f');
    const input = page.locator('[data-viewer-find-input="true"]');
    await input.fill('deterministic');
    await page.waitForFunction(() => /[1-9]/.test(document.querySelector('.viewer-find-bar__status').textContent));
    await input.fill('Please cover cancellation in this test');
    await page.waitForTimeout(400);
    const text = await page.locator('.viewer-find-bar__status').textContent();
    assert(!/[1-9]/.test(text), text);
    await page.close();
  });

  await check(`${margin}: readiness telemetry completes`, async () => {
    const page = await open('06-several-annotations', size);
    await page.waitForFunction(() => document.documentElement.dataset.productConversationFixtureOpenTelemetry, null, { timeout: 10_000 });
    const report = JSON.parse(await page.evaluate(() => document.documentElement.dataset.productConversationFixtureOpenTelemetry));
    assert(report.total_ms > 0, report);
    await page.close();
  });
}

await check('crossing 1260px keeps message widths, reading position and focus', async () => {
  const page = await open('06-several-annotations', { width: 1600, height: 1000, pane: 1259 });
  assert(await kind(page) === 'gutter', await kind(page));
  const widths = async () => JSON.stringify((await rows(page)).map(row => [row.split(' ')[0], row.split(' ')[2], row.split(' ')[3]]));
  const before = await widths();
  await items(page).nth(1).focus();
  await page.evaluate(() => { document.querySelector('[style*="width: 1259px"]').style.width = '1260px'; });
  await page.waitForFunction(() => document.querySelector('.annotation-card'));
  await page.waitForTimeout(300);
  assert(await kind(page) === 'cards', await kind(page));
  assert(await widths() === before, { before, after: await widths() });
  assert(await focusName(page) === 'Edit annotation 2', await focusName(page));
  assert(await page.evaluate(() => document.querySelector('[data-inline-reaction-message="reaction-answer"]').getBoundingClientRect().width) <= 800, 'too wide');
  await page.close();
});

for (const size of [{ width: 1100, height: 800, pane: 756 }, { width: 1100, height: 800 }]) {
  const at = size.pane ?? size.width;
  // Everything that could lie under the gutter's 8px reach, with code and tables widened and scrolled to their right edge.
  await check(`${at}px pane: nothing but row padding lies under the gutter's reach`, async () => {
    for (const story of ['annotations--01-empty', ...['compact-events-ordinary', 'desktop-multi-segment-qa-work', 'input-provenance-continuation', 'ember-tracking-observations', 'long-history-110-messages', 'rail-grouping', 'source-call-ordinary', 'sub-agent-opening', 'history-read-only'].map(id => `product-conversation--${id}`)]) {
      const page = await openStory(story, size);
      const pane = await page.locator('.conversation-panes').boundingBox();
      assert(pane.width === at, pane);
      const found = new Set();
      let boundaries = 0;
      for (let step = 0; step < 10; step++) {
        const result = await page.evaluate(async () => {
          const frame = () => new Promise(requestAnimationFrame);
          document.querySelectorAll('#messages details').forEach(item => { item.open = true; });
          document.querySelectorAll('#messages pre code').forEach(item => { if (!item.dataset.wide) { item.dataset.wide = 1; item.append(` ${'wide_'.repeat(80)}`); } });
          document.querySelectorAll('#messages td:last-child').forEach(item => { if (!item.dataset.wide) { item.dataset.wide = 1; item.append('wide'.repeat(80)); } });
          await frame(); await frame();
          document.querySelectorAll('#messages .virtual-transcript__row *').forEach(item => { if (item.scrollWidth > item.clientWidth) item.scrollLeft = 99999; });
          await frame();
          const slot = document.querySelector('.conversation-margin-slot');
          const left = slot.getBoundingClientRect().left;
          const clipOf = element => { let right = Infinity; for (let node = element; node && !node.matches('.virtual-transcript__row'); node = node.parentElement) if (getComputedStyle(node).overflowX !== 'visible') right = Math.min(right, node.getBoundingClientRect().right); return right; };
          const problems = []; let boundaries = 0;
          const report = (what, element, right) => { if (right > left + 0.5 && !element.closest('.conversation-history-boundary')) problems.push(`${what} ${element.tagName}.${element.className} +${(right - left).toFixed(1)}`); };
          for (const row of document.querySelectorAll('#messages .virtual-transcript__row')) {
            for (const element of row.querySelectorAll('*')) {
              const box = element.getBoundingClientRect();
              if (!box.width) continue;
              const right = Math.min(box.right, clipOf(element.parentElement));
              const style = getComputedStyle(element);
              if (element.matches('a, button, pre, table, summary, input, textarea, img, svg, [role="button"], [tabindex]')) report('control', element, right);
              if (['auto', 'scroll'].includes(style.overflowX) && element.scrollWidth > element.clientWidth) report('scroller', element, right);
              if (['auto', 'scroll'].includes(style.overflowY) && element.scrollHeight > element.clientHeight) report('scroller', element, right);
            }
            const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
            for (let node = walker.nextNode(); node; node = walker.nextNode()) {
              if (!node.data.trim()) continue;
              const clip = clipOf(node.parentElement);
              const range = document.createRange(); range.selectNodeContents(node);
              for (const box of range.getClientRects()) if (box.width && box.left < clip) report('text', node.parentElement, Math.min(box.right, clip));
            }
            const boundary = row.querySelector('.conversation-history-boundary');
            const view = document.querySelector('#messages').getBoundingClientRect();
            const box = boundary?.getBoundingClientRect();
            if (box && box.right > left + 4 && box.top + 10 > view.top && box.top + 10 < view.bottom) {
              const item = document.createElement('button'); item.className = 'annotation-margin-item annotation-marker';
              item.style.cssText = `top:${box.top - slot.getBoundingClientRect().top}px;height:44px`;
              slot.append(item);
              const hit = x => document.elementFromPoint(x, box.top + 10);
              if (!boundary.contains(hit(left + 4))) problems.push('an item covers a boundary');
              if (hit(left + 26) !== item) problems.push('an item lost its gutter over a boundary');
              item.remove();
              boundaries += 1;
            }
          }
          const messages = document.querySelector('#messages');
          messages.scrollTop = Math.max(0, messages.scrollTop - 600);
          return { problems, boundaries };
        });
        result.problems.forEach(problem => found.add(problem));
        boundaries += result.boundaries;
        await page.waitForTimeout(120);
      }
      assert(found.size === 0, { story, found: [...found].slice(0, 5) });
      if (story.endsWith('desktop-multi-segment-qa-work') && size.pane) assert(boundaries > 0, 'no boundary was checked');
      await page.close();
    }
  });

  await check(`${at}px pane: a press on the reach is the marker's, and selections reach the row's edge through it`, async () => {
    const page = await open('06-several-annotations', size);
    const marker = await items(page).first().boundingBox();
    assert(marker.width === 44 && marker.height === 44, marker);
    const first = await phrase(page, 'state patterns');
    const x = marker.x + 3;
    assert(await page.evaluate(([px, py]) => document.elementFromPoint(px, py)?.closest('.annotation-margin-item') !== null, [x, first.y]), 'the reach is not the marker');
    const line = await page.evaluate(() => { const paragraph = [...document.querySelectorAll('#messages p')].find(item => item.textContent.startsWith('Start with deterministic')); const range = document.createRange(); range.selectNodeContents(paragraph); return range.getClientRects()[0].right; });
    const text = await drag(page, { x: first.x + 1, y: first.y }, { x, y: first.y }, async () => {
      const held = await page.evaluate(([px, py]) => [document.querySelector('.conversation-panes').dataset.press, document.elementFromPoint(px, py)?.closest('.annotation-margin-item') === null], [x, first.y]);
      assert(held[0] === 'transcript' && held[1], held);
    });
    const end = await page.evaluate(() => [...getSelection().getRangeAt(0).getClientRects()].at(-1).right);
    assert(text.startsWith('state patterns') && Math.abs(end - line) < 8, { text, end, line });
    await page.locator('.reaction-pill').waitFor({ state: 'visible', timeout: 3000 });
    await clearSelection(page);
    await page.mouse.move(x, first.y);
    await page.mouse.down();
    assert(await page.evaluate(() => document.querySelector('.conversation-panes').dataset.press) === 'margin', 'press kind');
    await page.mouse.up();
    await page.locator('.annotation-popover').waitFor();
    await page.close();
  });
}

await check('loading older history keeps items aligned and the reading position', async () => {
  const page = await openStory('product-conversation--ordinary-lazy-history', { width: 1600, height: 1000 });
  const block = await page.evaluate(() => {
    const view = document.querySelector('#messages').getBoundingClientRect();
    for (const element of document.querySelectorAll('#messages [data-inline-reaction-message] .agent-text-block')) {
      const node = document.createTreeWalker(element, NodeFilter.SHOW_TEXT).nextNode();
      const range = document.createRange(); range.selectNodeContents(node);
      const box = range.getClientRects()[0];
      if (box && box.top > view.top + 30 && box.bottom < view.bottom - 30) return { x: box.left, y: box.top + box.height / 2, right: box.right };
    }
    return null;
  });
  assert(block, 'no annotatable line');
  await drag(page, { x: block.x + 1, y: block.y }, { x: Math.min(block.right - 1, block.x + 160), y: block.y });
  await page.locator('[aria-label="Your reaction"]').fill('Note before older history');
  await page.locator('.reaction-pill').getByRole('button', { name: 'Add to message' }).click();
  await settle(page);
  assert(await misalignment(page) <= 1, 'before');
  const before = await page.evaluate(() => [document.querySelector('#messages').scrollHeight, [...CSS.highlights.get('phoenix-pending-annotations')][0].getBoundingClientRect().top]);
  await page.evaluate(() => { document.querySelector('#messages').scrollTop = 0; });
  await page.mouse.move(800, 400);
  for (let step = 0; step < 4; step++) { await page.mouse.wheel(0, -300); await page.waitForTimeout(150); }
  await page.waitForFunction(height => document.querySelector('#messages').scrollHeight > height + 50, before[0], { timeout: 10_000 });
  await page.waitForTimeout(500);
  await page.locator('.draft-annotation-chip').click();
  await page.getByRole('button', { name: 'Show annotation 1 in conversation' }).click();
  await page.waitForFunction(() => !document.querySelector('dialog[open]'));
  await page.waitForTimeout(400);
  // The note is on the transcript's last lines, so its card may rest on the layer's bottom.
  const clamped = () => page.evaluate(() => {
    const slot = document.querySelector('.conversation-margin-slot').getBoundingClientRect();
    const passage = [...CSS.highlights.get('phoenix-pending-annotations')][0].getClientRects()[0].top;
    const card = document.querySelector('[aria-label="Edit annotation 1"]').getBoundingClientRect();
    return Math.abs(card.top - Math.min(passage, slot.bottom - card.height));
  });
  assert(await items(page).count() === 1 && await clamped() <= 1, { count: await items(page).count(), off: await clamped() });
  const older = await page.evaluate(() => {
    const node = document.createTreeWalker(document.querySelector('#messages .agent-text-block'), NodeFilter.SHOW_TEXT).nextNode();
    const range = document.createRange(); range.selectNodeContents(node);
    const box = range.getClientRects()[0];
    return { x: box.left, y: box.top + box.height / 2, right: box.right };
  });
  await drag(page, { x: older.x + 1, y: older.y }, { x: Math.min(older.right - 1, older.x + 120), y: older.y });
  await page.locator('[aria-label="Your reaction"]').fill('Note on an older message');
  await page.locator('.reaction-pill').getByRole('button', { name: 'Add to message' }).click();
  await settle(page);
  assert(await items(page).count() === 2, 'no card on the older message');
  const card = await page.getByRole('button', { name: 'Edit annotation 2' }).boundingBox();
  const passage = await page.evaluate(() => [...CSS.highlights.get('phoenix-pending-annotations')].map(range => range.getClientRects()[0].top).sort((a, b) => a - b)[0]);
  assert(Math.abs(card.y - passage) <= 1, { card: card.y, passage });
  await page.close();
});

await check('popover: prose press returns focus, control press keeps it, a selection keeps its pill', async () => {
  const page = await open('06-several-annotations', { width: 1100, height: 800 });
  const marker = items(page).first();
  const prose = await phrase(page, 'Retain the');
  await page.mouse.click(...await center(marker));
  await page.mouse.click(prose.x + 4, prose.y);
  await settle(page);
  assert(await page.locator('.annotation-popover').count() === 0 && await focusName(page) === 'Annotation 1', await focusName(page));
  await page.mouse.click(...await center(marker));
  await page.locator('#message-input').click();
  await settle(page);
  assert(await page.locator('.annotation-popover').count() === 0 && await page.evaluate(() => document.activeElement.id) === 'message-input', await focusName(page));
  await page.mouse.click(...await center(marker));
  const top = (await metrics(page)).top;
  await drag(page, { x: prose.x + 1, y: prose.y }, { x: prose.right + 40, y: prose.y });
  await page.locator('.reaction-pill').waitFor({ state: 'visible', timeout: 3000 });
  await page.keyboard.press('Enter');
  await settle(page);
  assert(await focusName(page) === 'Your reaction', await focusName(page));
  assert((await metrics(page)).top === top, 'the transcript moved');
  await page.close();
});

await check('popover: toggles on its marker, follows scrolling, and closes when the marker leaves', async () => {
  const page = await open('06-several-annotations', { width: 1100, height: 800 });
  const marker = items(page).nth(1);
  await page.mouse.click(...await center(marker));
  await page.locator('.annotation-popover').waitFor();
  await page.mouse.click(...await center(marker));
  await settle(page);
  assert(await page.locator('.annotation-popover').count() === 0, 'did not toggle');
  await page.mouse.click(...await center(marker));
  const offset = async () => (await page.locator('.annotation-popover').boundingBox()).y - (await marker.boundingBox()).y;
  assert(Math.abs(await offset()) <= 1, await offset());
  await page.evaluate(() => { document.querySelector('#messages').scrollTop += 60; });
  await settle(page);
  assert(Math.abs(await offset()) <= 1, { scrolled: await offset() });
  await page.evaluate(() => { document.querySelector('#messages').scrollTop += 400; });
  await settle(page);
  assert(await page.locator('.annotation-popover').count() === 0, 'stayed after its marker left');
  await page.close();
});

await check('popover: Escape order with a rail card, the reaction pill and Find', async () => {
  const page = await open('06-several-annotations', { width: 1100, height: 800 });
  const marker = items(page).first();
  const popover = page.locator('.annotation-popover');
  const card = page.locator('.conversation-rail-card');
  await page.mouse.click(...await center(marker));
  await page.mouse.move(...await center(page.locator('.conversation-rail .conversation-nav-item').nth(2)));
  await card.waitFor();
  await page.keyboard.press('Escape');
  assert(await card.count() === 0 && await popover.count() === 1, 'first Escape');
  await page.keyboard.press('Escape');
  await settle(page);
  assert(await popover.count() === 0 && await focusName(page) === 'Annotation 1', await focusName(page));
  const prose = await phrase(page, 'Retain the');
  await drag(page, { x: prose.x + 1, y: prose.y }, { x: prose.right, y: prose.y });
  await page.locator('.reaction-pill').waitFor();
  await marker.focus();
  await settle(page);
  // WebKit clears the selection, and with it an empty pill, when a button takes focus.
  const pills = await page.locator('.reaction-pill').count();
  await page.keyboard.press('Enter');
  await popover.waitFor();
  await page.keyboard.press('Escape');
  await settle(page);
  assert(await popover.count() === 0 && await page.locator('.reaction-pill').count() === pills && (pills === 1 || engine === webkit), { what: 'the popover first, then the pill', popover: await popover.count(), pill: await page.locator('.reaction-pill').count() });
  await clearSelection(page);
  await marker.focus();
  await page.keyboard.press('Enter');
  await page.keyboard.press(process.platform === 'darwin' ? 'Meta+f' : 'Control+f');
  await page.locator('.viewer-find-bar').waitFor();
  await settle(page);
  assert(await popover.count() === 0 && await page.evaluate(() => document.activeElement.matches('[data-viewer-find-input]')), { what: 'Find did not take focus', focus: await focusName(page) });
  await page.keyboard.press('Escape');
  await settle(page);
  assert(await page.locator('.viewer-find-bar').count() === 0 && !await page.evaluate(() => document.activeElement.matches('.annotation-margin-item')), { what: 'one Escape closes Find and focus stays out of the gutter', focus: await focusName(page) });
  await page.close();
});

for (const [surface, openSurface, isOpen, focused] of [
  ['the command palette', async page => { await page.keyboard.press('Control+p'); await page.locator('.cp-input').waitFor(); await page.keyboard.type('re'); },
    page => page.locator('.cp-overlay').count(), page => page.evaluate(() => document.activeElement?.matches('input'))],
  ['composer autocomplete', async page => { await page.evaluate(() => {
    const fetched = window.fetch;
    window.fetch = (input, init) => String(input).startsWith('/api/skills')
      ? Promise.resolve(Response.json({ skills: [{ name: 'review', description: 'Review', argument_hint: null, source: 'builtin', path: '/skills/review' }] }))
      : fetched(input, init);
  }); await page.locator('#message-input').focus(); await page.keyboard.press('End'); await page.keyboard.type(' /'); await page.locator('.iac-dropdown').waitFor(); },
    page => page.locator('.iac-dropdown').count(), page => page.evaluate(() => document.activeElement?.id === 'message-input')],
]) await check(`popover: ${surface} keeps its own Escape and focus`, async () => {
  const page = await open('06-several-annotations', { width: 1100, height: 800 });
  await items(page).first().click();
  await page.locator('.annotation-popover').waitFor();
  await openSurface(page);
  await settle(page);
  assert(await isOpen(page) > 0 && await focused(page), { what: 'did not open with focus', focus: await focusName(page) });
  await page.keyboard.press('Escape');
  await settle(page);
  assert(await isOpen(page) === 0, 'Escape did not reach the surface');
  const focus = await page.evaluate(() => [document.activeElement?.id, document.activeElement?.matches('.annotation-margin-item, .annotation-popover *')]);
  assert(!focus[1] && (surface !== 'composer autocomplete' || focus[0] === 'message-input'), focus);
  await page.close();
});

await check('popover: the shortcut help above it closes first', async () => {
  const page = await open('06-several-annotations', { width: 1100, height: 800 });
  await items(page).first().click();
  await page.locator('.annotation-popover').waitFor();
  await page.evaluate(() => window.dispatchEvent(new CustomEvent('toggle-shortcut-help')));
  await page.locator('.shortcut-help-panel').waitFor();
  await page.mouse.click(...await center(page.locator('.shortcut-help-row-description').first()));
  await settle(page);
  assert(await page.locator('.shortcut-help-panel').count() === 1 && await page.locator('.annotation-popover').count() === 1
    && await focusName(page) !== 'Annotation 1', { what: 'a press on the help reached the popover', focus: await focusName(page) });
  await page.keyboard.press('Escape');
  await settle(page);
  assert(await page.locator('.shortcut-help-panel').count() === 0 && await page.locator('.annotation-popover').count() === 1, 'one Escape closed more than the help');
  await page.keyboard.press('Escape');
  await settle(page);
  assert(await page.locator('.annotation-popover').count() === 0 && await focusName(page) === 'Annotation 1', await focusName(page));
  await page.close();
});

for (const [margin, size] of LAYOUTS) {
  await check(`${margin}: a blocking question hides the items, takes focus, and gives them back beside question chapters`, async () => {
    const page = await openStory('product-conversation--ask-navigation', size);
    const phase = async state => {
      await page.evaluate(detail => window.dispatchEvent(new CustomEvent('product-conversation-fixture-phase', { detail })), state);
      await page.waitForTimeout(400);
      await settle(page);
    };
    await phase({ type: 'idle' });
    await page.locator('#message-input').waitFor();
    for (const id of ['ask-pending', 'ask-fix']) {
      const at = await page.evaluate(message => {
        const paragraph = document.querySelector(`[data-inline-reaction-message="${message}"] .agent-text-block p`);
        paragraph.scrollIntoView({ block: 'center' });
        const node = document.createTreeWalker(paragraph, NodeFilter.SHOW_TEXT).nextNode();
        const range = document.createRange(); range.setStart(node, 4); range.setEnd(node, 24);
        const box = range.getClientRects()[0];
        return { x: box.left, y: box.top + box.height / 2, right: box.right };
      }, id);
      await drag(page, { x: at.x + 1, y: at.y }, { x: at.right - 1, y: at.y });
      await page.locator('[aria-label="Your reaction"]').fill(`Note on ${id}`);
      await page.locator('.reaction-pill').getByRole('button', { name: 'Add to message' }).click();
      await settle(page);
    }
    assert(await items(page).count() === 2 && await misalignment(page) <= 1, { placed: await items(page).count(), off: await misalignment(page) });
    const before = await rows(page);
    if (margin === 'gutter') {
      await items(page).last().click();
      await page.locator('.annotation-popover').waitFor();
    }
    await phase({
      type: 'awaiting_user_response', request_id: 'ask-request', ask_message_id: 'ask-pending',
      questions: [{ header: 'Rebuild', question: 'Online or offline?', options: [{ label: 'Online', description: '' }, { label: 'Offline', description: '' }], multiSelect: false }],
    });
    assert(await items(page).count() === 0 && await page.locator('.annotation-popover').count() === 0, 'items outlived the composer');
    assert(await page.evaluate(() => document.activeElement.closest('.question-panel') !== null), await focusName(page));
    assert(await page.locator('.conversation-rail .ask-pending').count() === 1, 'no pending question in the rail');
    const widths = list => list.map(row => row.split(' ')).map(([key, left, , width]) => [key, left, width].join(' ')).join();
    assert(widths(await rows(page)) === widths(before), { before, during: await rows(page) });
    await phase({ type: 'idle' });
    assert(await items(page).count() === 2 && await misalignment(page) <= 1, { returned: await items(page).count(), off: await misalignment(page) });
    for (const state of ['ask-answered', 'ask-dismissed', 'ask-closed']) {
      await page.locator(`.conversation-rail .${state}`).first().click();
      await page.waitForTimeout(500);
      await settle(page);
      const off = await items(page).count() > 0 ? await misalignment(page) : 0;
      assert(off <= 1 && (await metrics(page)).horizontal === 0, { state, off });
    }
    await page.close();
  });
}

await browser.close();
console.log(failures ? `${failures} failed` : 'all passed');
process.exitCode = failures ? 1 : 0;
