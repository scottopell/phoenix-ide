import { captureComposerFocus } from './capture-focus-regressions.mjs';
import { writeFile } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { buildLadleStoryUrl, runSurfaceCapture } from './capture-ladle-surface.mjs';

const measurements = [];
const trackingMeasurements = [];
const journeys = [];

async function assertMobileContinuation(page, id, viewport, outDir) {
  const input = page.locator('.product-conversation-page__composer #message-input');
  await input.waitFor();
  await input.fill('Unsent mobile draft');
  await input.evaluate(element => {
    window.__continuationComposer = element;
    element.setSelectionRange(3, 9);
  });
  const assertRetainedEditor = async () => {
    if (!await input.evaluate(element => element === window.__continuationComposer
      && document.activeElement === element && element.selectionStart === 3 && element.selectionEnd === 9)) {
      throw new Error('Continuation replaced the editor or lost native focus/selection');
    }
  };
  await page.evaluate(() => {
    window.dispatchEvent(new Event('product-conversation-fixture-hold-successor'));
    window.dispatchEvent(new Event('product-conversation-fixture-hold-successor-readback'));
  });
  const route = await page.locator('html').getAttribute('data-source-fixture-location');
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--before.png`, fullPage: true });
  await page.evaluate(() => window.dispatchEvent(new Event('product-conversation-fixture-continue')));
  await page.waitForFunction(() => {
    const streamUrl = document.documentElement.dataset.productConversationFixtureEventSourceLastUrl;
    if (!streamUrl || document.documentElement.dataset.productConversationFixtureActiveTranscriptSubscriptions !== '1') return false;
    const parsed = new URL(streamUrl, window.location.href);
    return parsed.pathname === '/api/conversation-reads/stream'
      && parsed.searchParams.get('reference') === 'fixture-successor';
  });
  await assertRetainedEditor();
  await page.evaluate(() => {
    window.dispatchEvent(new Event('product-conversation-fixture-release-successor-readback'));
    window.dispatchEvent(new Event('product-conversation-fixture-release-successor'));
  });
  await page.waitForFunction(() => document.documentElement.dataset.productConversationFixtureLastDeliveredInitMember === 'fixture-successor');
  await assertRetainedEditor();
  await page.evaluate(() => window.dispatchEvent(new Event('product-conversation-fixture-successor-message')));
  await page.getByText('Successor is streaming after the handoff.', { exact: true }).waitFor();
  if (await input.inputValue() !== 'Unsent mobile draft') throw new Error('Continuation lost the unsent draft');
  if (await page.locator('html').getAttribute('data-source-fixture-location') !== route) throw new Error('Continuation navigated the stable route');
  if (await page.getByRole('button', { name: 'Open continuation', exact: true }).count()) throw new Error('Redundant continuation action remains');
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--followed.png`, fullPage: true });
  await page.evaluate(() => window.dispatchEvent(new Event('product-conversation-fixture-stream-failure')));
  await page.waitForFunction(() => {
    const data = document.documentElement.dataset;
    return Number(data.productConversationFixtureLastDeliveredInitInstance) > Number(data.productConversationFixtureFailedTranscriptInstance)
      && data.productConversationFixtureLastDeliveredInitMember === 'fixture-successor'
      && data.productConversationFixtureActiveTranscriptSubscriptions === '1';
  });
  await page.evaluate(() => window.dispatchEvent(new Event('product-conversation-fixture-successor-message')));
  await page.getByText('Successor is streaming after reconnect.', { exact: true }).waitFor();
  if (await page.getByText('Successor is streaming after the handoff.', { exact: true }).count() !== 1) throw new Error('Reconnect duplicated/lost successor message');
  await assertRetainedEditor();
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--reconnected.png`, fullPage: true });
  journeys.push(`${id}/${viewport.name}: stable-route real SSE continuation, held cold hydration, retained native editor/focus/selection/draft, one subscription and new post-reconnect message; synthetic mobile browser only`);
}

async function assertSourceCall(page, id, viewport, outDir) {
  await page.evaluate(() => { window.__sourcePulseSeen = false; const observer = new MutationObserver(() => { if (document.querySelector('[data-tool-id="source-send-call"].jump-highlight')) window.__sourcePulseSeen = true; }); observer.observe(document.body, { subtree: true, attributes: true, attributeFilter: ["class"] }); });
  const expectedPath = id === 'source-call-global' ? '/global/source-member' : '/c/source-member';
  await page.getByRole('link', { name: /transcript ID .* · source call$/ }).click();
  await page.waitForFunction(path => document.documentElement.dataset.sourceFixtureLocation?.startsWith(path), expectedPath);
  const target = page.locator('[data-tool-id="source-send-call"]');
  await target.waitFor({ state: 'visible' });
  await page.waitForFunction(() => {
    const element = document.querySelector('[data-tool-id="source-send-call"]');
    const box = element?.getBoundingClientRect();
    return box && box.top >= 0 && box.bottom <= innerHeight && element.textContent.includes('Source jump fixture payload');
  });
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--source.png`, fullPage: true });
  if (!await page.evaluate(() => window.__sourcePulseSeen)) throw new Error("Exact source tool was not highlighted");
  const entry = await page.locator('html').getAttribute('data-source-fixture-location');
  const url = new URL(page.url()); url.searchParams.set('fixtureEntry', entry);
  await page.goto(url.href);
  await page.locator('[data-tool-id="source-send-call"]').waitFor({ state: 'visible' });
  if (await page.locator('[role="alert"]').count()) throw new Error('Source jump exposed an error alert');
  journeys.push(`${id}/${viewport.name}: receiver click and cold reload reach expanded exact source call`);
}

async function assertSupersededBoundary(page, id, viewport, outDir) {
  await page.evaluate(() => window.dispatchEvent(new Event('product-conversation-fixture-hold-older')));
  await page.getByRole('button', { name: 'Load context boundary 2', exact: true }).click();
  await page.waitForFunction(() => document.documentElement.dataset.productConversationFixtureOlderSnapshotRequests === '1');
  await page.getByRole('button', { name: /Member 3 request$/ }).click();
  await page.waitForFunction(() => document.documentElement.dataset.sourceFixtureLocation?.endsWith('#message-history-prompt-3'));
  await page.evaluate(() => window.dispatchEvent(new Event('product-conversation-fixture-release-older')));
  await page.getByRole('button', { name: 'Context boundary 2', exact: true }).waitFor();
  await page.waitForFunction(() => {
    const row = [...document.querySelectorAll('.virtual-transcript [data-render-unit-key]')].find(element => element.textContent.includes('Member 3 request'));
    const viewport = document.querySelector('.product-conversation-page__transcript .chat-main-area');
    if (!row || !viewport) return false;
    const rect = row.getBoundingClientRect(); const bounds = viewport.getBoundingClientRect();
    return document.documentElement.dataset.sourceFixtureLocation?.endsWith('#message-history-prompt-3') && rect.bottom > bounds.top && rect.top < bounds.bottom;
  });
  if (await fixtureValue(page, 'older-snapshot-requests') !== '1') throw new Error('Superseded boundary caused an unnecessary second page read');
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--superseded-boundary.png`, fullPage: true });
  if (!await page.locator('.product-conversation-page__composer #message-input').isEnabled() || !(await fixtureValue(page, 'event-source-last-url'))?.includes('history-3')) throw new Error('Reader selection changed newest-member composer ownership');
  journeys.push(`${id}/${viewport.name}: delayed unloaded-boundary read resolves after loaded prompt selection; actual shared reader retains new prompt URL and visible prompt, with newest composer unchanged`);
  const cleanUrl = new URL(page.url()); cleanUrl.hash = '';
  cleanUrl.searchParams.set('fixturePass', 'normal-history');
  await page.goto(cleanUrl.href);
  await page.waitForSelector(`[data-product-conversation-fixture-ready="${id}"]`);
}

async function assertLazyHistory(page, id, viewport, outDir) {
  const initialLocation = await page.locator('html').getAttribute('data-source-fixture-location');
  if (await fixtureValue(page, 'older-snapshot-requests') !== null) throw new Error('Older history was acquired before navigation');
  await page.getByRole('button', { name: 'Load context boundary 1', exact: true }).click();
  await page.waitForFunction(() => document.documentElement.dataset.productConversationFixtureOlderSnapshotRequests === '2');
  await page.getByRole('button', { name: 'Context boundary 1', exact: true }).waitFor();
  const boundary = page.locator('[data-render-unit-key="continue-history-1"] .conversation-history-boundary');
  await boundary.waitFor({ state: 'visible' });
  const disclosure = boundary.locator('details');
  if (await disclosure.getAttribute('open') !== null) throw new Error('Historical summary is not compact by default');
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--boundary-collapsed.png`, fullPage: true });
  await disclosure.locator('summary').click();
  await boundary.getByText('Preserved summary from member 1', { exact: true }).waitFor({ state: 'visible' });
  for (const value of ['history-1', 'history-2', 'continue-history-1']) await boundary.getByText(value, { exact: true }).waitFor();
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--boundary-expanded.png`, fullPage: true });
  await page.getByRole('button', { name: 'Context boundary 2', exact: true }).click();
  await page.waitForFunction(() => document.documentElement.dataset.sourceFixtureLocation?.endsWith('#message-continue-history-2'));
  if (await fixtureValue(page, 'older-snapshot-requests') !== '2') throw new Error('Loaded boundary requested a duplicate cursor page');
  await page.goBack();
  await page.waitForFunction(() => document.documentElement.dataset.sourceFixtureLocation?.endsWith('#message-continue-history-1'));
  await page.goBack();
  await page.waitForFunction(expected => document.documentElement.dataset.sourceFixtureLocation === expected, initialLocation);
  await page.goForward();
  await page.waitForFunction(() => document.documentElement.dataset.sourceFixtureLocation?.endsWith('#message-continue-history-1'));
  await page.goForward();
  await page.waitForFunction(() => document.documentElement.dataset.sourceFixtureLocation?.endsWith('#message-continue-history-2'));
  await page.getByRole('button', { name: /Member 2 answer/ }).click();
  const historicalSummary = page.locator('summary').filter({ hasText: /^Historical nonnested investigation$/ });
  await historicalSummary.waitFor({ state: 'visible' });
  const historicalDisclosure = historicalSummary.locator('..');
  if (await historicalDisclosure.getAttribute('open') !== null) throw new Error('Authored historical disclosure is not collapsed initially');
  await historicalSummary.click();
  await historicalDisclosure.locator('strong').filter({ hasText: /^historical prose marker$/ }).waitFor({ state: 'visible' });
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--authored-historical-disclosure.png`, fullPage: true });
  await page.getByRole('button', { name: /Member 1 answer/ }).click();
  const rejectedNested = page.locator('[data-render-unit-key="history-answer-1"]');
  await rejectedNested.getByText('<details><summary>Historical investigation</summary>', { exact: true }).waitFor({ state: 'visible' });
  await rejectedNested.locator('strong').filter({ hasText: /^nested prose marker$/ }).waitFor({ state: 'visible' });
  if (await rejectedNested.locator('.markdown-details').count()) throw new Error('Unsupported nested authored envelope was promoted');
  if (await fixtureValue(page, 'older-snapshot-requests') !== '2') throw new Error('Authored disclosure navigation reacquired loaded history');
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--nested-historical-fallback.png`, fullPage: true });
  journeys.push(`${id}/${viewport.name}: loaded historical prose uses one native nonnested Markdown disclosure; unsupported nested envelope remains visible literal syntax with ordinary Markdown body, independently of the literal persisted handoff summary and history-owned outer disclosure`);
  if (id.includes('global-lazy-history')) {
    await page.evaluate(() => { location.hash = '/global/history-3?source_transcript=history-1#message-history-answer-1'; });
    await page.waitForFunction(() => document.querySelector('.coordinator-conversation')?.hidden === false
      && document.documentElement.dataset.sourceFixtureLocation?.includes('source_transcript=history-1'));
    await page.getByRole('button', { name: /Member 2 request/ }).click();
    await page.waitForFunction(() => document.querySelector('.coordinator-conversation')?.hidden === false
      && document.documentElement.dataset.sourceFixtureLocation?.includes('source_transcript=history-2'));
    if (await fixtureValue(page, 'older-snapshot-requests') !== '2') throw new Error('Changing a validated Global source pin discarded acquired history');
    await page.getByRole('button', { name: /Member 1 request/ }).waitFor({ state: 'visible' });
    journeys.push(`${id}/${viewport.name}: changing validated Global member pins retains the acquired prefix and aggregate owner`);
  }
  const input = page.locator('.product-conversation-page__composer #message-input');
  await input.fill('Newest member remains writable after historical navigation');
  await input.press('Enter');
  await page.waitForFunction(() => document.documentElement.dataset.productConversationFixtureSendCount === '1');
  if (!(await fixtureValue(page, 'event-source-last-url'))?.includes('history-3')) throw new Error('Historical selection moved live/composer ownership');
  journeys.push(`${id}/${viewport.name}: unloaded exact boundary acquires two pages; collapsed/expanded original summary and provenance; loaded selection avoids duplicate read; browser Back/Forward crosses hashless entry using fixture HashRouter transport; newest member receives send`);
}

async function fixtureValue(page, name) {
  return page.locator('html').getAttribute(`data-product-conversation-fixture-${name}`);
}

async function assertTranscriptGeometry(page, id, viewport, theme) {
  const geometry = await page.evaluate(() => {
    const required = {
      transcript: document.querySelector('.product-conversation-page__transcript'),
      mainArea: document.querySelector('#main-area'),
      chatView: document.querySelector('#chat-view'),
      virtualTranscript: document.querySelector('.virtual-transcript'),
      title: document.querySelector('.product-conversation-page__title'),
      composer: document.querySelector('[data-testid="product-conversation-composer"], [data-testid="product-conversation-history"]'),
    };
    const missing = Object.entries(required).filter(([, element]) => !element).map(([name]) => name);
    if (missing.length) return { missing };
    const box = (element) => {
      const rect = element.getBoundingClientRect();
      return { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
    };
    const intersects = (a, b) => a.width > 0 && a.height > 0
      && a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y;
    const viewportBox = { x: 0, y: 0, width: window.innerWidth, height: window.innerHeight };
    const contained = (rect) => rect.x >= 0 && rect.y >= 0
      && rect.x + rect.width <= window.innerWidth
      && rect.y + rect.height <= window.innerHeight;
    const rows = [...document.querySelectorAll('.virtual-transcript__row')];
    return {
      display: getComputedStyle(required.transcript).display,
      transcript: box(required.transcript), mainArea: box(required.mainArea), chatView: box(required.chatView),
      virtualTranscript: box(required.virtualTranscript), title: box(required.title), composer: box(required.composer),
      visibleRealMessageRow: rows.some((row) => row.querySelector('.message.user, .message.agent, .message.meta') && intersects(box(row), viewportBox)),
      positiveRows: rows.filter((row) => { const rect = row.getBoundingClientRect(); return rect.width > 0 && rect.height > 0; }).length,
      horizontalOverflow: document.documentElement.scrollWidth > window.innerWidth,
      documentOverflow: document.documentElement.scrollWidth > window.innerWidth || document.documentElement.scrollHeight > window.innerHeight,
      viewportContained: contained(box(required.title)) && contained(box(required.composer))
        && contained(box(required.transcript)) && contained(box(required.mainArea))
        && contained(box(required.chatView)) && contained(box(required.virtualTranscript)),
    };
  });
  if ('missing' in geometry) throw new Error(`${id}/${theme}: missing ${geometry.missing.join(', ')}`);
  for (const name of ['transcript', 'mainArea', 'chatView', 'virtualTranscript']) {
    if (geometry[name].height <= 0 || geometry[name].width <= 0) throw new Error(`${id}/${theme}: ${name} has non-positive geometry`);
  }
  if (geometry.display !== 'flex' || !geometry.visibleRealMessageRow || geometry.positiveRows === 0
    || geometry.horizontalOverflow || geometry.documentOverflow || !geometry.viewportContained) {
    throw new Error(`${id}/${theme}: transcript/viewport containment assertion failed: ${JSON.stringify(geometry)}`);
  }
  measurements.push({ id, viewport: viewport.name, theme, ...geometry });
}

async function assertContinuationHandoff(page, viewport) {
  const handoff = page.locator('.context-exhausted-handoff');
  await handoff.waitFor({ state: 'visible' });
  const actions = ['Continue', 'Edit first', 'Copy handoff'];
  for (const name of actions) {
    const button = handoff.getByRole('button', { name });
    await button.scrollIntoViewIfNeeded();
    const box = await button.boundingBox();
    if (!box || box.width <= 0 || box.height < 44 || box.x < 0 || box.y < 0
      || box.x + box.width > viewport.width || box.y + box.height > viewport.height) {
      throw new Error(`${name} is not visibly reachable at ${viewport.width}x${viewport.height}: ${JSON.stringify(box)}`);
    }
  }
  await handoff.getByRole('button', { name: 'Copy handoff' }).click();
  await handoff.getByRole('button', { name: 'Edit first' }).click();
  const editor = handoff.getByRole('textbox', { name: 'Handoff' });
  await editor.scrollIntoViewIfNeeded();
  const editorBox = await editor.boundingBox();
  if (!editorBox || editorBox.y < 0 || editorBox.y + editorBox.height > viewport.height) {
    throw new Error(`handoff review editor is not reachable: ${JSON.stringify(editorBox)}`);
  }
  journeys.push(`continuation ${viewport.name}: Continue, review, and Copy are viewport-reachable at ${viewport.width}x${viewport.height}`);
}

async function assertHistoricalBoundary(page) {
  const boundary = page.getByRole('region', { name: 'Conversation continuation boundary' }).first();
  await boundary.waitFor({ state: 'visible' });
  await boundary.getByText('Conversation continued in the next segment').waitFor();
  const composer = page.locator('[data-testid="product-conversation-composer"] #message-input');
  await composer.waitFor({ state: 'visible' });
  journeys.push('completed predecessor: typed compacted boundary remains historical while latest successor composer stays active');
}

async function assertViewer(page, viewport, outDir) {
  const message = page.locator('.virtual-transcript__row .message.user, .virtual-transcript__row .message.agent').filter({ hasText: /./ }).first();
  await message.click({ button: 'right' });
  const contextMenu = page.locator('.msg-context-menu').filter({ visible: true });
  await contextMenu.waitFor({ state: 'visible' });
  await contextMenu.getByRole('button', {
    name: viewport.width >= 1280 ? 'Open in sidepanel' : 'Open in fullscreen',
  }).click();
  const viewer = page.getByRole(viewport.width >= 1280 ? 'region' : 'dialog', { name: /Message viewer/ });
  await viewer.waitFor();
  await page.screenshot({ path: `${outDir}/${viewport.name}--viewer-open.png`, fullPage: true });
  const box = await viewer.boundingBox();
  if (!box || box.x < 0 || box.y < 0 || box.x + box.width > viewport.width || box.y + box.height > viewport.height) {
    throw new Error(`message viewer escapes ${viewport.name} viewport`);
  }
  if (viewport.width >= 1280) {
    await page.locator('.product-conversation-page--split-pane .product-conversation-page__viewer-pane').waitFor();
    const transcript = await page.locator('.product-conversation-page__transcript').boundingBox();
    if (!transcript || transcript.width <= 0 || transcript.height <= 0) throw new Error('split pane removed transcript geometry');
  }
  let viewerClosedBySend = false;
  if (viewport.name === 'mobile-dark') {
    const uniqueNote = 'aggregate-viewer-note-5c47a2';
    await viewer.getByRole('button', { name: 'Add note to line 1' }).click({ force: true });
    await page.locator('.annotation-dialog .annotation-dialog-input').fill(uniqueNote);
    await page.getByRole('button', { name: 'Add Note', exact: true }).click();
    await viewer.getByRole('button', { name: 'Send notes' }).click();
    const composer = page.locator('[data-testid="product-conversation-composer"] #message-input');
    await composer.waitFor();
    if (!(await composer.inputValue()).includes(uniqueNote)) {
      throw new Error('aggregate viewer notes did not reach the real ProductConversation composer');
    }
    await viewer.waitFor({ state: 'hidden' });
    viewerClosedBySend = true;
    journeys.push('viewer notes: aggregate annotation reached the real latest-row composer draft');
  }
  if (!viewerClosedBySend) {
    await viewer.getByRole('button', { name: /Close/ }).click();
    await viewer.waitFor({ state: 'hidden' });
  }
  journeys.push(`viewer ${viewport.name}: overlay/pane in bounds and closes`);
}

async function assertComposer(page) {
  const unique = 'fixture-browser-send-7f4c7ad4';
  const input = page.locator('[data-testid="product-conversation-composer"] #message-input');
  await input.fill(unique);
  await page.getByRole('button', { name: 'Send message' }).click();
  await page.locator('html[data-product-conversation-fixture-send-count="1"]').waitFor();
  if (await fixtureValue(page, 'last-sent-text') !== unique) throw new Error('composer sent unexpected fixture payload');
  journeys.push('composer: real embedded composer submitted exactly one observed API send');
}

async function assertRetry(page, viewport, theme) {
  const before = Number(await fixtureValue(page, 'snapshot-requests') ?? '0');
  await page.getByRole('button', { name: 'Retry' }).click();
  await page.waitForFunction((previous) => Number(document.documentElement.dataset.productConversationFixtureSnapshotRequests ?? '0') > previous, before);
  await page.locator('[data-testid="product-conversation-transcript"]').waitFor();
  await assertTranscriptGeometry(page, 'error-recovered', viewport, theme);
  journeys.push('initial error: Retry made a second snapshot request and rendered ready transcript');
}

async function assertReconnect(page) {
  const beforeRows = await page.locator('.virtual-transcript__row').count();
  const beforeOpens = Number(await fixtureValue(page, 'event-source-opens') ?? '0');
  const beforeInits = Number(await fixtureValue(page, 'event-source-inits') ?? '0');
  const beforeInstance = Number(await fixtureValue(page, 'event-source-last-instance') ?? '0');
  await page.evaluate(() => window.dispatchEvent(new CustomEvent('product-conversation-fixture-stream-failure')));
  await page.waitForFunction(
    ({ opens, inits, instance }) => {
      const dataset = document.documentElement.dataset;
      return Number(dataset.productConversationFixtureEventSourceOpens ?? '0') === opens + 1
        && Number(dataset.productConversationFixtureEventSourceInits ?? '0') === inits + 1
        && Number(dataset.productConversationFixtureEventSourceLastInitializedInstance ?? '0') > instance;
    },
    { opens: beforeOpens, inits: beforeInits, instance: beforeInstance },
  );
  const replacementUrl = await fixtureValue(page, 'event-source-last-url') ?? '';
  const replacementParams = new URL(replacementUrl, page.url()).searchParams;
  if (Number(replacementParams.get('after_event_sequence') ?? '0') <= 0
    || replacementParams.get('transcript_generation') !== '1') {
    throw new Error(`replacement SSE omitted replay cursor/generation: ${replacementUrl}`);
  }
  await page.locator('[data-testid="product-conversation-composer"] .state-text').getByText('reconnected', { exact: true }).waitFor();
  const afterRows = await page.locator('.virtual-transcript__row').count();
  if (afterRows !== beforeRows) throw new Error(`reconnect duplicated transcript rows (${beforeRows} -> ${afterRows})`);
  journeys.push('ordinary latest-row SSE recovery: native failure caused production backoff, replacement EventSource, replay init, and no duplicate rows');
}

async function assertAlignedPrefixTail(page) {
  const transcript = page.locator('.virtual-transcript');
  const terminal = page.getByText(/TRANSCRIPT_TAIL_TERMINAL_ASSISTANT_VISIBLE/);
  await terminal.waitFor({ state: 'visible' });
  const tailEvidence = await page.evaluate(() => {
    const scroller = document.querySelector('.virtual-transcript');
    const rows = [...document.querySelectorAll('[data-render-unit-key]')];
    const terminalRow = rows.find((row) => row.textContent?.includes('TRANSCRIPT_TAIL_TERMINAL_ASSISTANT_VISIBLE'));
    if (!(scroller instanceof HTMLElement) || !(terminalRow instanceof HTMLElement)) return null;
    const viewport = scroller.getBoundingClientRect();
    const marker = terminalRow.getBoundingClientRect();
    return {
      lastMountedKey: rows.at(-1)?.getAttribute('data-render-unit-key'),
      terminalKey: terminalRow.getAttribute('data-render-unit-key'),
      terminalVisible: marker.bottom > viewport.top && marker.top < viewport.bottom,
      distanceFromTail: scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight,
    };
  });
  if (!tailEvidence
    || tailEvidence.terminalKey !== 'aligned-prefix-terminal-assistant'
    || tailEvidence.lastMountedKey !== tailEvidence.terminalKey
    || !tailEvidence.terminalVisible
    || Math.abs(tailEvidence.distanceFromTail) > 1) {
    throw new Error(`terminal assistant is not the mounted physical tail: ${JSON.stringify(tailEvidence)}`);
  }

  const assertCompleted = async (name, tool) => {
    const text = await tool.textContent() ?? '';
    const completed = await tool.locator('.tool-block-status.success').count()
      || await tool.locator('.compact-tool-card-status').filter({ hasText: /done|success/i }).count();
    if (!completed || /waiting for tool result|result not received|running/i.test(text)) {
      throw new Error(`${name} source tool is not completed: ${text}`);
    }
  };
  const steering = page.locator('[data-tool-id="aligned-prefix-steering-tool"]');
  await steering.waitFor();
  await assertCompleted('steering', steering);

  await transcript.evaluate((element) => element.scrollTo({ top: 0 }));
  const boundary = page.locator('[data-tool-id="aligned-prefix-boundary-tool"]');
  await boundary.waitFor();
  await page.waitForFunction(() => (
    Number(document.documentElement.dataset.productConversationFixtureOlderSnapshotRequests ?? '0') === 1
      && document.documentElement.dataset.productConversationFixtureOlderSnapshotPending === 'true'
  ));
  const anchorBefore = await boundary.boundingBox();
  if (!anchorBefore) throw new Error('boundary reader anchor has no visible geometry');
  if (await page.locator('.virtual-transcript').getByText('OLDER_READER_ANCHOR_PRESERVED').count()) {
    throw new Error('older prefix rendered before the pre-restoration anchor measurement');
  }
  await page.evaluate(() => window.dispatchEvent(new Event('product-conversation-fixture-release-older')));
  await page.locator('.virtual-transcript').getByText('OLDER_READER_ANCHOR_PRESERVED').waitFor({ state: 'attached' });
  const anchorAfter = await boundary.boundingBox();
  if (!anchorAfter || Math.abs(anchorAfter.y - anchorBefore.y) > 1) {
    throw new Error(`reader prefix restoration moved the boundary anchor: ${JSON.stringify({ anchorBefore, anchorAfter })}`);
  }
  await assertCompleted('boundary', boundary);

  await transcript.evaluate((element) => element.scrollTo({ top: element.scrollHeight }));
  await terminal.waitFor({ state: 'visible' });
  journeys.push('aligned latest row: prefix owner and queued steering completed; terminal assistant is physical tail; reader prefix anchor preserved');
}

async function assertLongHistory(page) {
  const transcript = page.locator('.virtual-transcript');
  await page.getByText('Older deep-link target from the real cursor page.').waitFor();
  await transcript.evaluate((element) => element.scrollTo({ top: element.scrollHeight }));
  await page.getByText('Final status summary: deterministic fixture transcript content for chronology validation.').waitFor();
  await transcript.evaluate((element) => element.scrollTo({ top: 0 }));
  await page.getByText('Older deep-link target from the real cursor page.').waitFor();
  const boundary = page.getByRole('region', { name: 'Conversation continuation boundary' }).filter({ hasText: 'A historical handoff boundary survives pagination.' });
  await boundary.waitFor({ state: 'visible' });
  await boundary.getByText('Review handoff').click();
  await boundary.getByText('A historical handoff boundary survives pagination.').waitFor({ state: 'visible' });
  journeys.push('long transcript: deep-linked older row, controlled scroll to newest row, and paginated handoff boundary visible');
}

async function assertDeepLink(page) {
  await page.locator('html[data-product-conversation-fixture-older-snapshot-requests="1"]').waitFor();
  const target = page.locator('#message-long-older-target, [data-message-id="long-older-target"]');
  await target.waitFor();
  await target.evaluate((element) => element.scrollIntoView());
  await page.locator('#message-long-older-target.jump-highlight, [data-message-id="long-older-target"].jump-highlight').waitFor();
  journeys.push('deep link: hash target fetched via real older cursor, virtualized visible, and marked');
}

async function assertRecallAndWork(page, viewport, outDir) {
  const work = page.locator('.product-conversation-page__work');
  await work.locator('summary').click();
  await work.getByText(/task-|Branch|PR #/).first().waitFor();
  await work.locator('summary').click();

  const recall = page.getByRole('button', { name: 'Recall' });
  await recall.click();
  const panel = page.getByRole('dialog', { name: 'Recall' });
  await panel.waitFor();
  const box = await panel.boundingBox();
  if (!box || box.x < 0 || box.y < 0 || box.x + box.width > viewport.width || box.y + box.height > viewport.height) {
    throw new Error(`Recall panel escaped ${viewport.name}: ${JSON.stringify(box)}`);
  }
  await panel.getByText('Which invariants carried across the whole conversation?').waitFor();
  await page.screenshot({ path: `${outDir}/${viewport.name}--recall-open.png`, fullPage: true });
  await panel.getByRole('button', { name: 'Close Recall' }).click();
  await panel.waitFor({ state: 'detached' });
  journeys.push(`Work and Recall ${viewport.name}: typed content visible; Recall in bounds and closes`);
}

async function revealRow(page, messageId) {
  const row = page.locator(`#message-${messageId}`);
  const scroller = page.locator('.virtual-transcript');
  const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await settle();
  if (await row.count()) return row;
  // Virtualized rows exist only near the viewport: sweep the scroller from the
  // top until the row mounts and stays mounted across a settled frame.
  await scroller.evaluate(element => { element.scrollTop = 0; });
  await settle();
  for (let step = 0; step < 80; step += 1) {
    if (await row.count()) {
      await settle();
      if (await row.count()) return row;
    }
    const moved = await scroller.evaluate(element => {
      const before = element.scrollTop;
      element.scrollTop = before + element.clientHeight * 0.4;
      return element.scrollTop !== before;
    });
    await settle();
    if (!moved && await row.count() === 0) break;
  }
  throw new Error(`Row ${messageId} never mounted in the virtual transcript`);
}

async function expandSystemInput(page, messageId) {
  const row = await revealRow(page, messageId);
  const toggle = row.locator('.system-input-toggle');
  await toggle.waitFor({ state: 'visible' });
  if (await toggle.getAttribute('aria-expanded') !== 'true') {
    await toggle.focus();
    await toggle.press('Enter');
    await page.waitForFunction(id => document.querySelector(`#message-${id} .system-input-toggle`)?.getAttribute('aria-expanded') === 'true', messageId);
  }
  return row;
}

async function assertCollapsedSystemInput(page, messageId, viewport, expectedSummary) {
  const row = await revealRow(page, messageId);
  const toggle = row.locator('.system-input-toggle');
  await toggle.waitFor({ state: 'visible' });
  if (await toggle.getAttribute('aria-expanded') !== 'false') throw new Error(`${messageId} system input was not collapsed by default`);
  if (await row.locator('.system-input-body').count()) throw new Error(`${messageId} collapsed system input rendered its body`);
  const summary = await toggle.textContent();
  if (!summary?.includes(expectedSummary)) throw new Error(`${messageId} collapsed summary ${JSON.stringify(summary)} lacks ${JSON.stringify(expectedSummary)}`);
  const height = await toggle.evaluate(element => element.getBoundingClientRect().height);
  if (viewport.hasTouch && height < 44) throw new Error(`${messageId} collapsed tap target is ${height}px (< 44px)`);
  const rowHeight = await row.evaluate(element => element.getBoundingClientRect().height);
  const compact = viewport.width <= 768;
  const summaryLines = await row.locator('.system-input-summary').evaluate(element => {
    const lineHeight = Number.parseFloat(getComputedStyle(element).lineHeight);
    return Math.round(element.getBoundingClientRect().height / lineHeight);
  });
  if (!Number.isFinite(summaryLines)) throw new Error(`${messageId} collapsed summary line count is not measurable`);
  const placement = await row.evaluate(element => {
    const sender = element.querySelector('.system-input-toggle .message-sender').getBoundingClientRect();
    const summaryElement = element.querySelector('.system-input-summary');
    const summaryRect = summaryElement.getBoundingClientRect();
    return {
      below: summaryRect.top >= sender.bottom - 1,
      clipped: summaryElement.scrollWidth > summaryElement.clientWidth || summaryElement.scrollHeight > summaryElement.clientHeight + 1,
    };
  });
  if (placement.below !== compact) throw new Error(`${messageId} collapsed summary is ${placement.below ? 'below' : 'beside'} its origin at ${viewport.width}px`);
  if (compact && viewport.width >= 390 && placement.clipped) throw new Error(`${messageId} collapsed summary is clipped at ${viewport.width}px`);
  const maxSummaryLines = compact ? 2 : 1;
  if (summaryLines > maxSummaryLines) throw new Error(`${messageId} collapsed summary spans ${summaryLines} lines (max ${maxSummaryLines})`);
  const maxRowHeight = compact ? 76 : 64;
  if (rowHeight > maxRowHeight) throw new Error(`${messageId} collapsed system input row is ${rowHeight}px (max ${maxRowHeight})`);
  trackingMeasurements.push({ id: messageId, viewport: viewport.name, collapsedToggleHeight: height, collapsedRowHeight: rowHeight });
}

// A selection dragged left and released over the rail is the start of its own
// line, at any height and any point of the rail; in the reactions story it
// still offers the annotate pill (REQ-CONV-023).
async function assertSelectionOverRail(page, id, width, theme, pill) {
  const fail = (what, detail) => { throw new Error(`${id}/${width}/${theme}: ${what}: ${JSON.stringify(detail)}`); };
  const away = () => page.mouse.move(width - 40, 20);
  await away();
  await page.waitForTimeout(250);
  const rail = await page.locator('.conversation-rail').boundingBox();
  const lines = await page.evaluate(() => {
    const view = document.querySelector('#messages').getBoundingClientRect();
    const found = [];
    // Closer to an edge than this, browsers scroll to extend any selection.
    for (const paragraph of document.querySelectorAll('#messages .agent-text-block p')) {
      const node = document.createTreeWalker(paragraph, NodeFilter.SHOW_TEXT).nextNode();
      if (!node || node.data.length < 12) continue;
      const range = document.createRange();
      const at = index => { range.setStart(node, index); range.setEnd(node, index + 1); return range.getBoundingClientRect(); };
      for (const start of [0, ...Array.from(node.data, (_, index) => index).filter(index => index > 0 && at(index).left < at(index - 1).left)]) {
        const end = start + 9;
        if (end >= node.data.length) continue;
        const box = at(end);
        if (Math.abs(box.top - at(start + 1).top) > 2 || box.top < view.top + 24 || box.bottom > view.bottom - 24) continue;
        found.push({ x: box.left, y: box.top + box.height / 2, text: node.data.slice(start, end) });
      }
    }
    return found;
  });
  if (lines.length < 2) fail('too few lines to select', lines);
  const sample = lines.length <= 4 ? lines : [0, 1, 2, 3].map(index => lines[Math.round(index * (lines.length - 1) / 3)]);
  for (const line of sample) {
    for (const x of [rail.x + rail.width - 3, rail.x + rail.width / 2, rail.x + 2]) {
      await page.evaluate(() => getSelection().removeAllRanges());
      await page.mouse.move(line.x, line.y);
      await page.mouse.down();
      await page.mouse.move(line.x - 30, line.y, { steps: 3 });
      await page.mouse.move(x, line.y, { steps: 8 });
      await page.waitForTimeout(pill ? 60 : 420);
      const held = await page.evaluate(() => ({ text: getSelection().toString(), card: document.querySelectorAll('.conversation-rail-card').length }));
      await page.mouse.up();
      const released = await page.evaluate(() => getSelection().toString());
      if (held.card || held.text.trim() !== line.text.trim() || released.trim() !== line.text.trim()) fail('selection over the rail', { x, line, held: { ...held, text: held.text.slice(0, 80) }, released: released.slice(0, 80) });
      const inert = await page.evaluate(() => getComputedStyle(document.querySelector('.conversation-rail')).pointerEvents);
      if (inert !== 'auto') fail('the rail stayed inert', inert);
      if (pill) {
        await page.locator('.reaction-pill').waitFor({ state: 'visible', timeout: 3000 });
        await page.locator('.reaction-pill').getByRole('button', { name: 'Dismiss reaction' }).click();
        await page.locator('.reaction-pill').waitFor({ state: 'detached', timeout: 3000 });
      }
    }
  }
  await page.evaluate(() => getSelection().removeAllRanges());
  // A drag that starts on the rail selects nothing.
  await page.mouse.move(rail.x + 40, sample[0].y);
  await page.mouse.down();
  await page.mouse.move(sample[0].x + 60, sample[0].y, { steps: 8 });
  const started = await page.evaluate(() => getSelection().toString());
  await page.mouse.up();
  if (started.trim()) fail('a drag from the rail selected text', started.slice(0, 80));
  await away();
  // The wheel over the rail never moves the transcript, at either end included.
  const scroll = () => page.evaluate(() => [document.querySelector('#messages').scrollTop, document.querySelector('#conversation-nav-trail').scrollTop]);
  await page.locator('#conversation-nav-trail').evaluate(element => { element.scrollTop = 0; });
  await page.mouse.move(rail.x + 40, rail.y + rail.height / 2);
  const [top] = await scroll();
  for (const delta of [-400, 200, 100000, 400]) {
    await page.mouse.wheel(0, delta);
    await page.waitForTimeout(120);
    const [now] = await scroll();
    if (now !== top) fail('the wheel over the rail moved the transcript', { delta, top, now });
  }
  await away();
}

async function assertReactionsOverRail(page, id, theme) {
  for (const [width, height, margin] of [[1100, 800, 'gutter'], [1600, 1000, 'cards']]) {
    await page.setViewportSize({ width, height });
    await page.waitForFunction(expected => document.querySelector('.conversation-margin-slot')?.dataset.conversationMargin === expected, margin);
    await page.waitForTimeout(300);
    await assertSelectionOverRail(page, id, width, theme, true);
  }
  journeys.push(`${id}: selections released over the rail keep their own line and offer the annotate pill at 1100 and 1600`);
}

// Faint-text rail: no chrome, contrast, and the supplementary card (REQ-CONV-023).
async function assertRailPresentation(page, id, outDir, theme, width, height) {
  const fail = (what, detail) => { throw new Error(`${id}/${width}/${theme}: ${what}: ${JSON.stringify(detail)}`); };
  const away = () => page.mouse.move(width - 40, 20);
  const pause = ms => page.waitForTimeout(ms);
  const card = page.locator('.conversation-rail-card');
  const geometry = () => page.evaluate(() => JSON.stringify([...document.querySelectorAll('#conversation-nav-trail > *, #messages, .virtual-transcript-row, #input-area')].map(element => {
    const box = element.getBoundingClientRect(); return [box.left, box.top, box.width, box.height].map(value => Math.round(value * 10) / 10);
  })));
  await page.evaluate(() => document.activeElement?.blur());
  await away();
  await pause(500);
  const rest = await page.evaluate(() => {
    const style = element => getComputedStyle(element);
    const clear = color => /transparent|, 0\)$/.test(color);
    const background = element => { for (let node = element; node; node = node.parentElement) if (!clear(style(node).backgroundColor)) return style(node).backgroundColor; return 'rgb(255, 255, 255)'; };
    const luminance = color => color.match(/[\d.]+/g).slice(0, 3).map(value => { const channel = value / 255; return channel <= 0.03928 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4; }).reduce((sum, channel, index) => sum + channel * [0.2126, 0.7152, 0.0722][index], 0);
    const nav = document.querySelector('.conversation-rail');
    const base = background(nav);
    const contrast = element => { const [high, low] = [luminance(style(element).color), luminance(base)].sort((a, b) => b - a); return (high + 0.05) / (low + 0.05); };
    const rows = [...document.querySelectorAll('#conversation-nav-trail > *')];
    const sides = ['Top', 'Right', 'Bottom', 'Left'];
    return {
      sharedBackground: base === background(document.querySelector('#messages')),
      navBorders: sides.map(side => parseFloat(style(nav)[`border${side}Width`])).reduce((a, b) => a + b, 0) + (style(nav).boxShadow === 'none' ? 0 : 1),
      badges: rows.filter(row => !clear(style(row).backgroundColor) || style(row).boxShadow !== 'none' || style(row).opacity !== '1'
        || sides.some(side => parseFloat(style(row)[`border${side}Width`]) > 0)).length,
      wrapped: rows.filter(row => row.offsetHeight > 19).length,
      weights: [...new Set(rows.map(row => style(row).fontWeight))],
      width: nav.offsetWidth,
      prompt: contrast(nav.querySelector('.user, .meta')), active: contrast(nav.querySelector('.active')),
      promptColor: style(nav.querySelector('.user, .meta')).color,
    };
  });
  if (!rest.sharedBackground || rest.navBorders || rest.badges || rest.wrapped || rest.weights.join() !== '400'
    || rest.width !== (width >= 1280 ? 180 : 150) || rest.prompt < 4.5 || rest.active < 4.5) fail('rest presentation', rest);
  await page.screenshot({ path: `${outDir}/${id}--${width}x${height}--${theme}--rest.png` });

  const visibleRows = () => page.evaluate(() => {
    const view = document.querySelector('#conversation-nav-trail').getBoundingClientRect();
    return [...document.querySelectorAll('#conversation-nav-trail > *')].filter(row => {
      const box = row.getBoundingClientRect(); return box.top >= view.top && box.bottom <= view.bottom;
    }).map(row => ({ key: row.dataset.rowKey, y: row.getBoundingClientRect().top + 8 }));
  });
  const railX = await page.evaluate(() => document.querySelector('#conversation-nav-trail').getBoundingClientRect().left + 40);
  const point = async key => { const found = (await visibleRows()).find(row => row.key === key); await page.mouse.move(railX, found.y); };
  const open = async key => { await away(); await pause(250); await point(key); await card.waitFor({ state: 'visible', timeout: 3000 }); };
  const before = await geometry();
  const rows = await visibleRows();
  // The first and last visible rows put the card at the viewport's edges.
  for (const { key } of [rows[0], rows[Math.floor(rows.length / 2)], rows.at(-1)]) {
    await open(key);
    await page.waitForFunction(color => getComputedStyle(document.querySelector('.conversation-rail .user, .conversation-rail .meta')).color !== color, rest.promptColor);
    const shown = await page.evaluate(() => {
      const box = document.querySelector('.conversation-rail-card').getBoundingClientRect();
      const rail = document.querySelector('.conversation-rail');
      return {
        box: [box.left, box.top, box.right, box.bottom], rightOfRail: box.left >= rail.getBoundingClientRect().right,
        inside: box.left >= 0 && box.top >= 0 && box.right <= window.innerWidth && box.bottom <= window.innerHeight,
        focusInside: document.querySelector('.conversation-rail-card').contains(document.activeElement),
        described: document.querySelector(`[aria-describedby="${CSS.escape(document.querySelector('.conversation-rail-card').id)}"]`)?.dataset.rowKey,
        overflow: document.documentElement.scrollWidth > window.innerWidth,
      };
    });
    if (!shown.inside || !shown.rightOfRail || shown.focusInside || shown.described !== key || shown.overflow) fail('card placement', { key, shown });
    if (await geometry() !== before) fail('hover moved the layout', key);
  }
  await page.screenshot({ path: `${outDir}/${id}--${width}x${height}--${theme}--card.png` });
  const key = rows[Math.floor(rows.length / 2)].key;
  await open(key);
  const box = await card.boundingBox();
  await page.mouse.move(box.x + 20, box.y + 12, { steps: 8 });
  await pause(500);
  if (await card.count() !== 1) fail('card vanished under the pointer', key);
  await page.keyboard.press('Escape');
  if (await card.count()) fail('Escape left the card', key);
  await open(key);
  await away();
  await pause(500);
  if (await card.count()) fail('card outlived the pointer', key);
  await open(key);
  await page.locator('#conversation-nav-trail').evaluate(element => { element.scrollTop += element.scrollTop > 20 ? -20 : 20; });
  await pause(150);
  if (await card.count()) fail('card outlived a rail scroll', key);
  await assertSelectionOverRail(page, id, width, theme, false);
  // One Escape dismisses only the card, with find open behind it.
  await away();
  await page.keyboard.press(process.platform === 'darwin' ? 'Meta+f' : 'Control+f');
  const find = page.locator('[data-viewer-find-input]');
  await find.waitFor();
  await page.evaluate(() => document.activeElement?.blur());
  await open((await visibleRows())[1].key);
  await page.keyboard.press('Escape');
  await card.waitFor({ state: 'detached' });
  if (await find.count() !== 1) fail('one Escape dismissed the card and find', null);
  await page.keyboard.press('Escape');
  await find.waitFor({ state: 'detached' });
  // A row other than the described one is clickable while the card shows.
  await away();
  await pause(250);
  const current = await visibleRows();
  await open(current[2].key);
  const prompt = current.find(row => row.key.startsWith('rail-prompt') && row.key !== current[2].key);
  await page.mouse.click(railX, prompt.y);
  await page.waitForFunction(key => {
    const view = document.querySelector('#messages').getBoundingClientRect();
    const box = document.querySelector(`#message-${key}`)?.getBoundingClientRect();
    return box && Math.abs(box.top - view.top) < 60;
  }, prompt.key);
  // Keyboard-visible focus opens the card and keeps focus on the row.
  await away();
  await page.keyboard.press(process.env.PLAYWRIGHT_BROWSER === 'webkit' ? 'Alt+Tab' : 'Tab');
  await card.waitFor({ state: 'visible', timeout: 3000 });
  if (!await page.evaluate(() => document.querySelector('#conversation-nav-trail').contains(document.activeElement))) fail('keyboard card moved focus', null);
  await page.evaluate(() => document.activeElement.blur());
  if (await card.count()) fail('card outlived blur', null);
  await away();
  await pause(500);
  await page.waitForFunction(color => getComputedStyle(document.querySelector('.conversation-rail .user, .conversation-rail .meta')).color === color, rest.promptColor);
}

// Folded replies in the rail; the strip keeps one pill per chapter (REQ-CONV-023).
async function assertRailGrouping(page, id, viewport, outDir, theme) {
  if (viewport.isMobile) {
    if (await page.locator('.conversation-rail__earlier').count()) throw new Error(`${id}: the strip folded replies`);
    await page.waitForFunction(() => document.querySelectorAll('#conversation-nav .conversation-nav-item').length > 64);
    return;
  }
  const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(resolve)))));
  const state = () => page.evaluate(() => {
    const trail = document.querySelector('#conversation-nav-trail');
    const messages = document.querySelector('#messages');
    const top = messages.getBoundingClientRect().top;
    const row = [...messages.querySelectorAll('[data-render-unit-key]')].find(candidate => candidate.getBoundingClientRect().bottom > top + 1);
    const view = trail.getBoundingClientRect();
    const active = [...trail.querySelectorAll('[data-active="true"]')];
    const inside = element => { const box = element.getBoundingClientRect(); return box.top >= view.top - 1 && box.bottom <= view.bottom + 1; };
    return {
      transcriptRow: row.dataset.renderUnitKey, transcriptTop: row.getBoundingClientRect().top, url: location.href,
      counts: trail.querySelectorAll('.conversation-rail__earlier').length, active: active.length,
      activeIsCount: !!active[0]?.matches('.conversation-rail__earlier'),
      activePairInside: active.length === 1 && inside(active[0]) && inside(active[0].nextElementSibling ?? active[0]),
      maxScroll: trail.scrollHeight - trail.clientHeight,
    };
  });
  for (const [width, height, margin] of [[1100, 800, 'gutter'], [1600, 1000, 'cards']]) {
    await page.setViewportSize({ width, height });
    await page.waitForFunction(expected => document.querySelector('.conversation-margin-slot')?.dataset.conversationMargin === expected, margin);
    // Put a folded reply at the top of the transcript.
    await page.locator('#messages').evaluate(element => { element.scrollTop = element.scrollHeight * 0.62; });
    await settle();
    // Row heights are measured as they mount, so step until a folded reply is current.
    for (let step = 0; step < 12 && !(await state()).activeIsCount; step += 1) {
      await page.locator('#messages').evaluate(element => { element.scrollTop += 150; });
      await settle();
    }
    const before = await state();
    if (before.counts !== 16 || before.active !== 1 || !before.activeIsCount || !before.activePairInside) {
      throw new Error(`${id}/${width}: folded rail assertion failed: ${JSON.stringify(before)}`);
    }
    await page.screenshot({ path: `${outDir}/${id}--${width}x${height}--${theme}--collapsed.png` });
    const toggle = page.locator('.conversation-rail__earlier[data-active="true"]');
    const key = await toggle.getAttribute('data-row-key');
    const row = page.locator(`[data-row-key="${key}"]`);
    // Partially scrolled out at the top: the case where scroll anchoring could move it.
    for (const partial of [false, true]) {
      if (partial) await row.evaluate(element => { element.parentElement.scrollTop = element.offsetTop + 4; });
      await settle();
      for (const expanded of ['true', 'false']) {
        const held = await state();
        const offset = await row.evaluate(element => element.getBoundingClientRect().top);
        await row.evaluate(element => element.click());
        await page.waitForFunction(([selector, value]) => document.querySelector(selector)?.getAttribute('aria-expanded') === value, [`[data-row-key="${key}"]`, expanded]);
        await settle();
        const now = await state();
        const moved = await row.evaluate(element => element.getBoundingClientRect().top) - offset;
        const clamped = await row.evaluate(element => { const trail = element.parentElement; return Math.abs(trail.scrollTop - (trail.scrollHeight - trail.clientHeight)) < 1.5; });
        if ((Math.abs(moved) > 1 && !clamped) || now.transcriptRow !== held.transcriptRow || Math.abs(now.transcriptTop - held.transcriptTop) > 1 || now.url !== held.url || now.active !== 1) {
          throw new Error(`${id}/${width}: toggle moved something (partial=${partial}, expanded=${expanded}): ${JSON.stringify({ moved, held, now })}`);
        }
        if (!partial && expanded === 'true') await page.screenshot({ path: `${outDir}/${id}--${width}x${height}--${theme}--expanded.png` });
      }
    }
    await row.focus();
    await row.press('Enter');
    await page.keyboard.press('Tab');
    const next = await page.evaluate(() => document.activeElement?.textContent ?? '');
    if (!/^Step \d+\.1 /.test(next)) throw new Error(`${id}/${width}: Tab from the count row reached ${JSON.stringify(next)}`);
    await row.evaluate(element => element.click());
    await settle();
    if (!await row.evaluate(element => element === document.activeElement)) throw new Error(`${id}/${width}: collapsing lost keyboard focus`);
    await assertRailPresentation(page, id, outDir, theme, width, height);
  }
  journeys.push(`${id}/${viewport.name}: folded replies, current count row with its latest reply in view, toggles move neither rail row nor transcript, keyboard order, focus after collapse`);
}

// Every navigation tier, independent of the matrix viewport (REQ-CONV-023).
async function assertNavigationSurface(page, id, viewport, outDir, theme) {
  if (viewport.isMobile && viewport.width !== 390) return;
  const sizes = viewport.isMobile ? [[390, 844]] : [[1024, 768], [1100, 800, 'gutter'], [1600, 1000, 'cards']];
  for (const [width, height, margin] of sizes) {
    await page.setViewportSize({ width, height });
    const expected = width <= 1024 || id === 'rail-navigation-narrow-pane'
      ? { surface: 'strip', margin: null }
      : { surface: 'rail', margin };
    await page.waitForFunction(({ surface, margin }) => document.querySelector('.conversation-panes')?.dataset.navSurface === surface
      && (document.querySelector('.conversation-margin-slot')?.dataset.conversationMargin ?? null) === margin, expected);
    await page.waitForFunction(() => document.querySelector('#conversation-nav-trail [data-active="true"]'));
    // With the strip the composer shares the reading column's center; WebKit's
    // classic scrollbar (8px, themed) takes width from that column only.
    const offsetLimit = process.env.PLAYWRIGHT_BROWSER === 'webkit' ? 4.5 : 1;
    const observed = await page.evaluate(() => {
      const trail = document.querySelectorAll('#conversation-nav-trail');
      const box = element => element?.getBoundingClientRect();
      const active = box(trail[0].querySelector('[data-active="true"]'));
      const nav = box(document.querySelector('#conversation-nav'));
      const slot = document.querySelector('.conversation-margin-slot');
      const slotBox = box(slot);
      const rows = [...document.querySelectorAll('.virtual-transcript-row')].map(box);
      return {
        trails: trail.length, rail: !!document.querySelector('#conversation-nav.conversation-rail'),
        items: trail[0].querySelectorAll('.conversation-nav-item').length,
        activeInside: active.top >= nav.top - 1 && active.bottom <= nav.bottom + 1,
        margin: slot?.dataset.conversationMargin ?? null, slotInScroller: !!slot?.closest('#messages'),
        rowMax: Math.max(...rows.map(row => row.width)),
        overlap: !!slotBox && rows.some(row => row.right > slotBox.left + 0.5),
        columnOffset: (() => {
          const center = value => (value.left + value.right) / 2;
          return Math.abs(center(rows.at(-1)) - center(box(document.querySelector('#input-area form'))));
        })(),
        // The composer spans the pane, under the rail and the margin.
        composerEdgeGap: (() => {
          const pane = box(document.querySelector('.conversation-panes'));
          const composer = box(document.querySelector('#input-area'));
          return Math.max(Math.abs(composer.left - pane.left), Math.abs(composer.right - pane.right));
        })(),
        statusFullWidth: Math.abs(box(document.querySelector('#state-bar'))?.width - box(document.querySelector('.product-conversation-page')).width) < 1,
        overflow: document.documentElement.scrollWidth > window.innerWidth,
      };
    });
    if (observed.trails !== 1 || observed.rail !== (expected.surface === 'rail') || observed.margin !== expected.margin
      || observed.items <= 64 || !observed.activeInside || observed.rowMax > 800.5 || observed.overlap || observed.overflow
      || !observed.statusFullWidth || observed.composerEdgeGap > 1
      || (expected.surface === 'strip' && observed.columnOffset > offsetLimit) || (observed.margin !== null && !observed.slotInScroller)) {
      throw new Error(`${id}/${width}: navigation surface assertion failed: ${JSON.stringify(observed)}`);
    }
    await page.screenshot({ path: `${outDir}/${id}--${width}x${height}--${theme}.png` });
  }
  if (id === 'rail-navigation' && !viewport.isMobile) {
    const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(resolve)))));
    const position = () => page.evaluate(() => {
      const view = document.querySelector('#messages');
      const top = view.getBoundingClientRect().top;
      const row = [...view.querySelectorAll('[data-render-unit-key]')].find(candidate => candidate.getBoundingClientRect().bottom > top + 1);
      return { key: row.dataset.renderUnitKey, sameScroller: view.dataset.railProbe === '1', tailGap: view.scrollHeight - view.scrollTop - view.clientHeight };
    });
    await page.locator('#messages').evaluate(element => { element.dataset.railProbe = '1'; });
    for (const reader of ['tail', 'middle']) {
      if (reader === 'middle') await page.locator('#messages').evaluate(element => { element.scrollTop = element.scrollHeight / 3; });
      await settle();
      const before = await position();
      for (const [width, surface] of [[1000, 'strip'], [1600, 'rail'], [1000, 'strip'], [1600, 'rail']]) {
        await page.setViewportSize({ width, height: 1000 });
        await page.waitForFunction(expected => document.querySelector('.conversation-panes')?.dataset.navSurface === expected, surface);
        await settle();
        const after = await position();
        if (!after.sameScroller || (reader === 'tail' ? after.tailGap > 2 : after.key !== before.key)) {
          throw new Error(`${id}: ${reader} reader moved crossing to ${surface}: ${JSON.stringify({ before, after })}`);
        }
      }
    }
    const target = page.locator('#conversation-nav').getByRole('button', { name: /: 6\. Write the regression/ });
    await target.focus();
    await target.press('Enter');
    await page.waitForFunction(() => {
      const row = document.querySelector('#message-rail-prompt-5')?.getBoundingClientRect();
      const view = document.querySelector('#messages').getBoundingClientRect();
      return row && row.bottom > view.top && row.top < view.bottom;
    });
    await page.waitForFunction(() => document.querySelector('#conversation-nav [data-active="true"]')?.textContent.startsWith('6. '));
    await page.screenshot({ path: `${outDir}/${id}--1600x1000--${theme}--jumped.png` });
    journeys.push(`${id}/${viewport.name}: strip/rail tiers, one trail, StateBar width, margin slot in scroller, and keyboard jump from the rail`);
  }
}

// The status line must not paint over the full-screen process inspector, and an
// Escape from the page body closes open details without leaving the page.
async function assertStatusLineLayers(page, id, outDir) {
  const size = page.viewportSize();
  await page.setViewportSize({ width: 1100, height: 800 });
  const url = new URL(page.url());
  const toggle = page.locator('.statebar-conversation-extension-toggle');
  await toggle.waitFor();
  // The fixture does not mount the app's window-level Escape-to-list shortcut,
  // so observe whether the key would have reached it.
  await page.evaluate(() => {
    window.__escapesAtWindow = 0;
    window.addEventListener('keydown', event => { if (event.key === 'Escape') window.__escapesAtWindow += 1; });
  });
  await toggle.click();
  await page.getByText('Model', { exact: true }).click();
  await page.evaluate(() => document.activeElement?.blur());
  await page.keyboard.press('Escape');
  const reached = await page.evaluate(() => window.__escapesAtWindow);
  if (await toggle.getAttribute('aria-expanded') !== 'false' || reached !== 0) {
    throw new Error(`${id}: Escape with focus on the body did not stay with details: ${reached} reached the window`);
  }
  url.searchParams.set('fixtureEntry', '/product-conversations/fixture-product-conversation?viewer=inspect&handle=b-1');
  await page.goto(url.href);
  await page.locator('.pinsp-panel').waitFor();
  const covered = await page.evaluate(() => {
    const bar = document.querySelector('#state-bar').getBoundingClientRect();
    const y = bar.top + bar.height / 2;
    return [bar.left + 20, (bar.left + bar.right) / 2, bar.right - 20].map(x => !!document.elementFromPoint(x, y)?.closest('.pinsp-panel'));
  });
  if (covered.includes(false)) throw new Error(`${id}: the status line paints over the process inspector: ${JSON.stringify(covered)}`);
  await page.screenshot({ path: `${outDir}/${id}--inspector-1100x800.png` });
  url.searchParams.delete('fixtureEntry');
  await page.setViewportSize(size);
  await page.goto(url.href);
  await page.waitForSelector(`[data-product-conversation-fixture-ready="${id}"]`);
  journeys.push(`${id}: process inspector covers the status line at 1100px; Escape from the body closes details and reaches no window shortcut`);
}

async function assertAskNavigation(page, viewport, outDir, theme) {
  if (viewport.isMobile && viewport.width !== 390) return;
  for (const [width, height] of viewport.isMobile ? [[390, 844]] : [[1024, 768], [1100, 800], [1600, 1000]]) {
    await page.setViewportSize({ width, height });
    const surface = width <= 1024 ? 'strip' : 'rail';
    await page.waitForFunction(expected => document.querySelector('.conversation-panes')?.dataset.navSurface === expected, surface);
    await page.waitForFunction(() => document.querySelector('#conversation-nav [data-active="true"]') && document.querySelector('.ask-pending'));
    const observed = await page.evaluate(() => {
      const nav = document.querySelector('#conversation-nav').getBoundingClientRect();
      const pending = document.querySelector('.ask-pending').getBoundingClientRect();
      return {
        asks: [...document.querySelectorAll('.conversation-nav-item.ask')].map(item => item.className.match(/ask-(\w+)/)[1]),
        active: document.querySelectorAll('#conversation-nav [data-active="true"]').length,
        pendingInside: pending.left >= nav.left - 1 && pending.right <= nav.right + 1 && pending.top >= nav.top - 1 && pending.bottom <= nav.bottom + 1,
        rejected: document.querySelector('#conversation-nav').textContent.includes('must not be a stop'),
        overflow: document.documentElement.scrollWidth > window.innerWidth,
      };
    });
    if (observed.asks.join() !== 'closed,dismissed,answered,pending' || observed.active !== 1 || !observed.pendingInside || observed.rejected || observed.overflow) {
      throw new Error(`ask-navigation/${width}: ${JSON.stringify(observed)}`);
    }
    // The active stop changed with the viewport; its colour transition is not the settled style.
    await page.evaluate(() => Promise.all(document.getAnimations().filter(item => item instanceof CSSTransition).map(item => item.finished.catch(() => {}))));
    const styles = () => page.evaluate(() => [...document.querySelectorAll('.conversation-nav-item')].map(item => {
      const label = item.querySelector('.conversation-rail__label') ?? item;
      const marker = getComputedStyle(label, '::before');
      return { ask: item.className.match(/ask-(\w+)/)?.[1] ?? null, kind: item.classList.contains('assistant') ? 'reply' : item.classList.contains('user') ? 'prompt' : 'other', active: item.dataset.active === 'true',
        color: getComputedStyle(item).color, weight: getComputedStyle(item).fontWeight, marker: marker.content, markerColor: marker.color, markerWeight: marker.fontWeight };
    }));
    await page.mouse.move(width / 2, height / 4);
    await page.evaluate(() => Promise.all(document.getAnimations().filter(item => item instanceof CSSTransition).map(item => item.finished.catch(() => {}))));
    const primary = await page.evaluate(() => { const probe = document.createElement('i'); probe.style.color = 'var(--text-primary)'; document.body.append(probe); const { color } = getComputedStyle(probe); probe.remove(); return color; });
    const checkStyles = (rows, raised) => {
      const idle = rows.filter(row => !row.active);
      const reply = idle.find(row => row.kind === 'reply').color;
      const bad = [
        ...rows.filter(row => row.ask && (row.marker !== '"?"' || row.markerColor !== row.color || row.markerWeight !== row.weight)),
        ...rows.filter(row => !row.ask && row.marker !== 'none'),
        ...idle.filter(row => row.ask === 'pending' && row.color !== primary),
        ...(surface === 'rail' ? idle.filter(row => row.ask && row.ask !== 'pending' && row.color !== reply) : []),
        ...(surface === 'rail' && !raised ? idle.filter(row => row.ask !== 'pending' && row.color === primary) : []),
      ];
      if (bad.length) throw new Error(`ask-navigation/${width}/${raised ? 'raised' : 'rest'}: ${JSON.stringify({ bad, reply, primary })}`);
      return reply;
    };
    const atRest = checkStyles(await styles(), false);
    await page.screenshot({ path: `${outDir}/ask-navigation--${width}x${height}--${theme}.png` });
    if (surface === 'rail') {
      await page.locator('#conversation-nav').hover({ position: { x: 30, y: 8 } });
      await page.waitForFunction(color => getComputedStyle(document.querySelector('.conversation-nav-item.assistant:not(.active)')).color !== color, atRest);
      await page.evaluate(() => Promise.all(document.getAnimations().filter(item => item instanceof CSSTransition).map(item => item.finished.catch(() => {}))));
      checkStyles(await styles(), true);
      await page.locator('.ask-answered').hover();
      await page.getByRole('tooltip').getByText('Question · answered', { exact: true }).waitFor();
      await page.screenshot({ path: `${outDir}/ask-navigation--${width}x${height}--${theme}--card.png` });
      await page.mouse.move(width / 2, height / 4);
      await page.getByRole('tooltip').waitFor({ state: 'detached' });
    }
    if (surface === 'strip') {
      const stays = await page.locator('#conversation-nav').evaluate(nav => {
        nav.scrollLeft = 0;
        return document.querySelector('.ask-pending').getBoundingClientRect().right <= nav.getBoundingClientRect().right + 1;
      });
      if (!stays) throw new Error(`ask-navigation/${width}: pending question scrolled out of the strip`);
      await page.screenshot({ path: `${outDir}/ask-navigation--${width}x${height}--${theme}--strip-start.png` });
      for (const state of ['dismissed', 'answered']) {
        const covered = await page.locator('#conversation-nav').evaluate((nav, name) => {
          const item = nav.querySelector(`.ask-${name}`);
          nav.scrollLeft = item.offsetLeft - 16;
          return item.getBoundingClientRect().left >= nav.querySelector('.ask-pending').getBoundingClientRect().left;
        }, state);
        if (covered) throw new Error(`ask-navigation/${width}: ${state} question is under the pinned one`);
        await page.screenshot({ path: `${outDir}/ask-navigation--${width}x${height}--${theme}--strip-${state}.png` });
      }
    }
  }
  journeys.push(`ask-navigation/${viewport.name}: four ask states, one active stop, rejected ask absent, pending ask visible on load`);
}

async function assertQueuedAskNavigation(page, viewport, outDir, theme) {
  if (viewport.isMobile && viewport.width !== 390) return;
  const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(resolve)))));
  for (const [width, height] of viewport.isMobile ? [[390, 844], [320, 700]] : [[1024, 768], [700, 800], [1100, 800], [1600, 1000]]) {
    await page.setViewportSize({ width, height });
    const surface = width <= 1024 ? 'strip' : 'rail';
    await page.waitForFunction(expected => document.querySelector('.conversation-panes')?.dataset.navSurface === expected, surface);
    await page.waitForFunction(() => document.querySelectorAll('#conversation-nav .conversation-nav-item').length >= 16 && document.querySelector('.ask-pending'));
    await settle();
    await page.mouse.move(width / 2, height / 4);
    await page.screenshot({ path: `${outDir}/ask-navigation-queued--${width}x${height}--${theme}.png` });
    if (surface === 'rail') continue;
    for (const direction of ['ltr', 'rtl']) {
      await page.locator('#conversation-nav').evaluate((nav, value) => { nav.style.direction = value; }, direction);
      for (const [edge, side] of [['start', 0], ['middle', 0.5], ['end', 1]]) {
        const observed = await page.locator('#conversation-nav').evaluate((nav, { share, rtl }) => {
          nav.scrollLeft = (rtl ? -1 : 1) * share * (nav.scrollWidth - nav.clientWidth);
          const bar = nav.getBoundingClientRect();
          const pinned = nav.querySelector('.pill-pinned').getBoundingClientRect();
          const pill = nav.querySelector('.ask-pending').getBoundingClientRect();
          const items = [...nav.querySelectorAll('.conversation-nav-item:not(.ask-pending)')].map(item => item.getBoundingClientRect());
          const outermost = share === 0 ? items[0] : share === 1 ? items.at(-1) : null;
          const covered = outermost ? Math.min(outermost.right, pinned.right) - Math.max(outermost.left, pinned.left) : 0;
          return { inside: pill.left >= bar.left - 0.5 && pill.right <= bar.right + 0.5, covered: Math.max(0, covered), overflow: document.documentElement.scrollWidth > window.innerWidth };
        }, { share: side, rtl: direction === 'rtl' });
        if (!observed.inside || observed.covered > 0.5 || observed.overflow) {
          throw new Error(`ask-navigation-queued/${width}/${direction}/${edge}: ${JSON.stringify(observed)}`);
        }
        if (direction === 'ltr') await page.screenshot({ path: `${outDir}/ask-navigation-queued--${width}x${height}--${theme}--strip-${edge}.png` });
      }
      await page.locator('#conversation-nav').evaluate(nav => { nav.style.direction = ''; });
    }
    // The pinned pill is its own offset parent; becoming current must not move the strip.
    await page.locator('#conversation-nav').evaluate(nav => { nav.scrollLeft = nav.scrollWidth; });
    const before = await page.locator('#conversation-nav').evaluate(nav => nav.scrollLeft);
    await page.locator('.ask-pending').click();
    await settle();
    await page.locator('#conversation-nav').evaluate((nav, left) => { nav.scrollLeft = left; }, before);
    await page.locator('#messages').evaluate(view => { view.scrollTop += 8; });
    await page.waitForFunction(() => document.querySelector('.ask-pending')?.dataset.active === 'true');
    await settle();
    const after = await page.locator('#conversation-nav').evaluate(nav => nav.scrollLeft);
    if (Math.abs(after - before) > 1) throw new Error(`ask-navigation-queued/${width}: strip moved ${before} -> ${after} when the pinned question became current`);
    await page.screenshot({ path: `${outDir}/ask-navigation-queued--${width}x${height}--${theme}--active.png` });
    // Keyboard focus on an item under the pinned question brings it clear.
    await page.locator('#conversation-nav').evaluate(nav => {
      nav.scrollLeft = nav.scrollWidth;
      const items = [...nav.querySelectorAll('.conversation-nav-item')];
      items[items.findIndex(item => item.classList.contains('ask-answered')) - 1].focus({ preventScroll: true });
    });
    await page.keyboard.press('Tab');
    const focused = await page.evaluate(() => document.activeElement.matches('.ask-answered'));
    if (!focused) throw new Error(`ask-navigation-queued/${width}: Tab did not reach the answered question`);
    const clear = await page.evaluate(() => {
      const nav = document.querySelector('#conversation-nav');
      const pinned = nav.querySelector('.pill-pinned').getBoundingClientRect();
      const box = document.activeElement.getBoundingClientRect();
      const bar = nav.getBoundingClientRect();
      return box.left >= bar.left - 1 && box.right <= bar.right + 1 && (box.right <= pinned.left + 1 || box.left >= pinned.right - 1);
    });
    if (!clear) throw new Error(`ask-navigation-queued/${width}: focused item is hidden by the pinned question`);
    // A press on an item the pinned question half covers must not move it.
    const press = await page.locator('#conversation-nav').evaluate(nav => {
      document.activeElement.blur();
      const item = nav.querySelector('.conversation-nav-item');
      nav.scrollLeft = item.offsetWidth / 2 + item.getBoundingClientRect().left - nav.getBoundingClientRect().left + nav.scrollLeft;
      const box = item.getBoundingClientRect();
      return { x: box.right - 6, y: box.top + box.height / 2, left: nav.scrollLeft };
    });
    await page.mouse.move(press.x, press.y);
    await page.mouse.down();
    const pressedLeft = await page.locator('#conversation-nav').evaluate(nav => nav.scrollLeft);
    await page.mouse.up();
    if (Math.abs(pressedLeft - press.left) > 1) throw new Error(`ask-navigation-queued/${width}: pressing a partly hidden item moved the strip`);
    await page.waitForFunction(() => location.hash.includes('ask-prompt') || document.querySelector('#conversation-nav .conversation-nav-item')?.dataset.active === 'true');
  }
  journeys.push(`ask-navigation-queued/${viewport.name}: pending question held at both strip edges (LTR and RTL) without covering the outermost item, and no strip jump when it becomes current`);
}

async function assertSubAgentOpening(page, viewport, outDir, theme) {
  const nav = page.locator('#conversation-nav');
  await page.waitForFunction(() => document.querySelectorAll('#conversation-nav .conversation-nav-item').length >= 1);
  const opening = nav.getByRole('button', { name: /^Sub-agent task · assigned by the parent conversation: Audit migration 193/ });
  if (await opening.count() !== 1) throw new Error('Sub-agent opening task is not exactly one navigation stop');
  if (await nav.getByRole('button', { name: /^System input:/ }).count()) throw new Error('Sub-agent system input appeared as a navigation stop');
  const openingRow = await revealRow(page, 'sub-agent-opening');
  if (!await openingRow.evaluate(element => element.classList.contains('user') && !element.classList.contains('system-input-message'))) {
    throw new Error('Sub-agent opening did not render as an ordinary prompt');
  }
  if (!(await openingRow.locator('.message-content').textContent())?.startsWith('Audit migration 193')) throw new Error('Sub-agent opening text is not visible');
  await assertCollapsedSystemInput(page, 'sub-agent-system-input', viewport, 'Sub-agent results (1 completed)');
  await page.screenshot({ path: `${outDir}/sub-agent-opening--${viewport.name}--${theme}--nav-and-opening.png` });
  journeys.push(`sub-agent opening (${viewport.name}): opening task is a navigable ordinary prompt; later system input collapsed and off the strip`);
}

async function assertEmberTracking(page, id, viewport, outDir) {
  const scroller = page.locator('.virtual-transcript');
  const nav = page.locator('#conversation-nav');
  await page.waitForFunction(() => document.querySelectorAll('#conversation-nav .conversation-nav-item').length >= 1);
  // Machine-made inputs are excluded from navigation by typed provenance; a
  // user-origin payload that merely looks like an observation stays navigable.
  if (await nav.getByRole('button', { name: /^System input:|Ember tracking · captured snapshot/ }).count()) throw new Error('System-generated input appeared as a navigation stop');
  if (id === 'ember-tracking-fallback') {
    const spoofPill = nav.getByRole('button', { name: /Saved Ember tracking observation:/ });
    if (await spoofPill.count() !== 1) throw new Error('User-origin lookalike must remain exactly one navigation stop');
    await spoofPill.click();
    await page.waitForFunction(() => document.documentElement.dataset.sourceFixtureLocation?.endsWith('#message-tracking-spoof'));
    const spoof = page.locator('#message-tracking-spoof');
    await spoof.locator('.message-content').waitFor({ state: 'visible' });
    if (await spoof.locator('.ember-tracking-card, .system-input-toggle').count()
      || !await spoof.locator('.message-content').textContent().then(text => text?.startsWith('[Saved Ember tracking observation:'))) {
      throw new Error('tracking-spoof was promoted or lost its exact original prefix');
    }
    await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--tracking-spoof.png`, fullPage: true });
    for (const [target, prefix] of [['tracking-malformed', '[Saved Ember tracking observation:'], ['tracking-unknown', 'Unknown system observation:']]) {
      await assertCollapsedSystemInput(page, target, viewport, prefix);
      const row = await expandSystemInput(page, target);
      await row.locator('.message-content').waitFor({ state: 'visible' });
      if (await row.locator('.ember-tracking-card').count() || !await row.locator('.message-content').textContent().then(text => text?.startsWith(prefix))) {
        throw new Error(`${target} was promoted to a card or lost its exact original prefix`);
      }
      await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--${target}.png`, fullPage: true });
    }
    await assertCollapsedSystemInput(page, 'tracking-history-due', viewport, 'Ember tracking · 5 active · 2 review flagged');
    const history = await expandSystemInput(page, 'tracking-history-due');
    await history.locator('.ember-tracking-card').waitFor({ state: 'visible' });
    if (await page.evaluate(() => document.documentElement.scrollWidth > innerWidth)) throw new Error('Tracking lookalike caused horizontal overflow');
    await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--fallback.png`, fullPage: true });
    journeys.push(`${id}/${viewport.name}: system inputs absent from navigation; user-origin exact payload spoof stays a navigation stop with original text; malformed and unknown system-origin payloads collapse and expand to original text; historical real observation collapses and expands to a card`);
    return true;
  }
  if (await nav.getByRole('button', { name: /Summarize the captured observations/ }).count() !== 1) throw new Error('User request beside observations must remain a navigation stop');
  for (const target of ['tracking-history-due', 'tracking-current-due']) {
    await assertCollapsedSystemInput(page, target, viewport, 'Ember tracking · 5 active · 2 review flagged · review: Review deployment evidence before release');
  }
  await assertCollapsedSystemInput(page, 'tracking-current-null', viewport, 'Ember tracking · 4 active');
  const composer = page.locator('.product-conversation-page__composer #message-input');
  await composer.waitFor({ state: 'visible' });
  await composer.fill('Unsent tracking QA draft');
  await composer.focus();
  if (!await composer.evaluate(element => document.activeElement === element)) throw new Error('Composer focus was lost');
  if (await page.evaluate(() => document.documentElement.scrollWidth > innerWidth)) throw new Error('Tracking presentation caused horizontal overflow');
  await revealRow(page, 'tracking-current-due');
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--collapsed.png`, fullPage: true });

  const due = await expandSystemInput(page, 'tracking-current-due');
  await due.locator('.ember-tracking-card').waitFor({ state: 'visible' });
  if (await due.locator('.ember-tracking-card details').first().getAttribute('open') !== null) throw new Error('Saved observation details were not collapsed');
  const details = due.locator('.ember-tracking-card > details');
  const summary = details.locator(':scope > summary');
  await summary.focus();
  await summary.press('Enter');
  await page.waitForFunction(() => document.querySelector('#message-tracking-current-due .ember-tracking-card > details')?.open === true);
  await details.getByText('3 entries omitted from captured page; more were available at capture.', { exact: true }).waitFor();
  await details.getByText('Review deployment evidence before release · requested work · tracking at capture · review flagged', { exact: true }).waitFor();
  const raw = details.locator(':scope > details');
  await raw.locator('summary').focus();
  await raw.locator('summary').press('Enter');
  await raw.locator('pre').waitFor({ state: 'visible' });
  const original = await raw.locator('pre').textContent();
  const expectedOriginal = await page.locator('[data-tracking-expected-payload]').getAttribute('data-tracking-expected-payload');
  if (!expectedOriginal || original !== expectedOriginal) {
    throw new Error('Raw original was not preserved byte-for-byte as a producer envelope and payload');
  }
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write']);
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--raw.png`, fullPage: true });
  const mobileCopy = viewport.width <= 768;
  if (!mobileCopy) {
    await summary.scrollIntoViewIfNeeded();
    await summary.click({ button: 'right' });
  }
  const copyButton = mobileCopy
    ? due.getByRole('button', { name: 'Copy system observation' })
    : page.getByRole('button', { name: 'Copy as Markdown', exact: true });
  await copyButton.scrollIntoViewIfNeeded();
  await copyButton.focus();
  const beforeCopyScroll = await scroller.evaluate(element => element.scrollTop);
  await copyButton.click();
  if (mobileCopy) await due.getByRole('button', { name: 'Copied!' }).waitFor();
  await page.waitForFunction(expected => navigator.clipboard.readText().then(text => text === expected), expectedOriginal);
  const copied = await page.evaluate(() => navigator.clipboard.readText());
  if (copied !== original) throw new Error('Copy did not preserve the original producer payload');
  const afterCopyScroll = await scroller.evaluate(element => element.scrollTop);
  if (Math.abs(afterCopyScroll - beforeCopyScroll) > 3) throw new Error(`Copy jumped the transcript scroller: ${beforeCopyScroll} -> ${afterCopyScroll}`);
  trackingMeasurements.push({ id, viewport: viewport.name, beforeCopyScroll, afterCopyScroll });
  await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--expanded.png`, fullPage: true });
  const toggle = due.locator('.system-input-toggle');
  await toggle.focus();
  await toggle.press('Enter');
  await page.waitForFunction(() => document.querySelector('#message-tracking-current-due .system-input-toggle')?.getAttribute('aria-expanded') === 'false');

  const nullRow = await expandSystemInput(page, 'tracking-current-null');
  await nullRow.locator('.ember-tracking-card').waitFor({ state: 'visible' });
  if (await nullRow.locator('.ember-tracking-topic').count()) throw new Error('Null cue incorrectly advertises a review topic');
  if (await composer.inputValue() !== 'Unsent tracking QA draft' || !await composer.isEnabled()) throw new Error('Expanding observations changed latest composer ownership');
  journeys.push(`${id}/${viewport.name}: observations absent from navigation and collapsed to one line (>=44px on touch); in-place expand, keyboard disclosure/raw original, exact copy, null cue and latest composer ownership; virtual transcript scroller stays stable during copy`);
  return true;
}

async function writeReport(outDir) {
  const report = [
    '# ProductConversation deterministic browser UAT', '',
    'Event-driven only: fixture-ready markers, locator state, and recorded fixture API calls. No journey sleeps.', '',
    '## Core geometry/theme matrix', '',
    '| Scenario | Viewport | Theme | transcript h | main h | chat h | virtual h | positive rows | overflow |',
    '| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |',
    ...measurements.map((item) => `| ${item.id} | ${item.viewport} | ${item.theme} | ${item.transcript.height} | ${item.mainArea.height} | ${item.chatView.height} | ${item.virtualTranscript.height} | ${item.positiveRows} | ${item.horizontalOverflow ? 'yes' : 'no'} |`),
    '', '## Tracking measurements', ...trackingMeasurements.map(item => `- ${JSON.stringify(item)}`),
    '', '## Deterministic interaction coverage', ...journeys.map((journey) => `- ${journey}`), '',
    'Screenshots and journeys cover only the scenarios selected for this run. Geometry, viewer, and Recall coverage is present only where recorded above. Lazy-history fixtures use HashRouter so browser Back/Forward exercises actual browser history without a Phoenix server; this is not production-path cold-reload or physical-device acceptance. Emulated zero-inset viewports cannot prove physical notch geometry. Shared runner fails on unexpected console, page, request, and >=400 response failures.',
    `Browser engine: ${process.env.PLAYWRIGHT_BROWSER ?? 'chromium'}.`, '',
  ].join('\n');
  await writeFile(path.join(outDir, 'UAT_REPORT.md'), report);
}

runSurfaceCapture({
  surface: 'product-conversation',
  readyAttribute: 'data-product-conversation-fixture-ready',
  outDir: process.env.PRODUCT_CONVERSATION_QA_OUT ?? 'qa-artifacts/product-conversation',
  viewportMatrix: [
    { name: 'desktop-light', width: 1440, height: 900 }, { name: 'desktop-dark', width: 1440, height: 900 },
    { name: 'mobile-light', width: 390, height: 844, isMobile: true, hasTouch: true }, { name: 'mobile-dark', width: 390, height: 844, isMobile: true, hasTouch: true },
    { name: 'tracking-393-dark', width: 393, height: 852, isMobile: true, hasTouch: true },
  ],
  urlForStory: ({ storyKey, id, viewport }) => {
    const theme = viewport.name.endsWith('-light') ? 'light' : 'dark';
    const fixtureHash = id === 'long-history-110-messages' ? '#message-long-older-target' : '';
    const baseUrl = process.env.LADLE_URL ?? `http://127.0.0.1:${process.env.LADLE_PORT ?? 61123}/`;
    return buildLadleStoryUrl(baseUrl, storyKey, { fixtureTheme: theme, fixtureHash,
      ...(['ordinary-lazy-history', 'global-lazy-history', 'ember-tracking-observations', 'ember-tracking-fallback'].includes(id) ? { fixtureBrowserHistory: '1' } : {}),
    });
  },
  preparePage: async ({ page }) => {
    await page.route('**/api/**', route => route.abort('blockedbyclient'));
  },
  captureStory: async ({ page, id, outDir, viewport }) => {
    if (id === 'ember-tracking-observations' || id === 'ember-tracking-fallback') {
      const theme = await fixtureValue(page, 'theme') ?? 'dark';
      await assertTranscriptGeometry(page, id, viewport, theme);
      return assertEmberTracking(page, id, viewport, outDir);
    }
    if (id === 'composer-focus') {
      await captureComposerFocus({ page, outDir, viewport });
      return false;
    }
    if (id === 'mobile-continuation-ordinary' || id === 'mobile-continuation-global') {
      await assertMobileContinuation(page, id, viewport, outDir);
      return;
    }
    const theme = await fixtureValue(page, 'theme') ?? 'dark';
    if (id === 'ordinary-lazy-history' || id === 'global-lazy-history') {
      await assertSupersededBoundary(page, id, viewport, outDir);
      await assertLazyHistory(page, id, viewport, outDir);
      return false;
    }
    if (id === 'source-call-global' || id === 'source-call-ordinary') { await assertSourceCall(page, id, viewport, outDir); return false; }
    if (id === 'inline-message-reactions' && !viewport.isMobile) await assertReactionsOverRail(page, id, theme);
    if (id === 'rail-grouping') { await assertRailGrouping(page, id, viewport, outDir, theme); return false; }
    if (id === 'rail-navigation' || id === 'rail-navigation-narrow-pane') { await assertNavigationSurface(page, id, viewport, outDir, theme); return false; }
    if (id === 'ask-navigation-queued') { await assertQueuedAskNavigation(page, viewport, outDir, theme); return false; }
    if (id === 'ask-navigation') { await assertAskNavigation(page, viewport, outDir, theme); return false; }
    if (id === 'sub-agent-opening') { await assertTranscriptGeometry(page, id, viewport, theme); await assertSubAgentOpening(page, viewport, outDir, theme); return false; }
    if (!['loading', 'error'].includes(id)) await assertTranscriptGeometry(page, id, viewport, theme);
    await page.screenshot({ path: `${outDir}/${id}--${viewport.name}--${theme}--initial.png`, fullPage: true });
    if (id === 'mobile-open' && viewport.name === 'mobile-dark') {
      await assertViewer(page, viewport, outDir);
      await assertReconnect(page);
      await assertComposer(page);
    }
    if (id === 'mobile-context-exhausted' && viewport.name === 'mobile-dark') {
      await assertContinuationHandoff(page, viewport);
    }
    if (id === 'awaiting-continuation' && viewport.name === 'mobile-dark') {
      await page.getByText('Compacting conversation...', { exact: true }).waitFor({ state: 'visible' });
      if (await page.locator('[data-testid="product-conversation-composer"] #message-input').count()) {
        throw new Error('awaiting continuation exposed an ordinary composer');
      }
      journeys.push('awaiting continuation: compacting progress replaces the aggregate composer');
    }
    if (id === 'desktop-multi-segment-qa-work' && viewport.name === 'desktop-dark') {
      await assertStatusLineLayers(page, id, outDir);
      await assertHistoricalBoundary(page);
    }
    if (id === 'desktop-multi-segment-qa-work' && viewport.name === 'desktop-light') {
      await assertViewer(page, viewport, outDir);
      await assertRecallAndWork(page, viewport, outDir);
    }
    if (id === 'desktop-multi-segment-qa-work' && viewport.name === 'mobile-dark') {
      await assertRecallAndWork(page, viewport, outDir);
    }
    if (id === 'error' && viewport.name === 'mobile-dark') await assertRetry(page, viewport, theme);
    if (id === 'latest-row-aligned-prefix-tail' && viewport.name === 'mobile-dark') {
      await assertAlignedPrefixTail(page);
    }
    if (id === 'long-history-110-messages') {
      if (viewport.name === 'mobile-dark') await assertLongHistory(page);
      if (viewport.name === 'desktop-dark') await assertDeepLink(page);
    }
    return false;
  },
  onComplete: writeReport,
});
