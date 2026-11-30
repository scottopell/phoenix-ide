import { execFile, spawn } from 'node:child_process';
import { promisify } from 'node:util';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import process from 'node:process';
import { buildLadleStoryUrl, selectCaptureEntries } from './capture-ladle-surface.mjs';

const exec = promisify(execFile);
const root = fileURLToPath(new URL('../', import.meta.url));
const base = process.env.LADLE_URL ?? 'http://127.0.0.1:61123/';
const out = path.resolve(root, process.env.ANNOTATION_QA_OUT ?? 'qa-artifacts/annotations');
const session = `annotation-design-${process.pid}`;
// Each layout states the margin it must produce, so nothing is inferred from a width.
const layouts = selectCaptureEntries([
  { name: 'cards', width: 1600, height: 1000, margin: 'cards' },
  { name: 'pane-1260', width: 1600, height: 1000, pane: 1260, margin: 'cards' },
  { name: 'pane-1259', width: 1600, height: 1000, pane: 1259, margin: 'gutter' },
  { name: 'gutter', width: 1100, height: 800, margin: 'gutter' },
  { name: 'no-margin', width: 1280, height: 800, pane: 740, margin: null },
  { name: 'tablet', width: 1024, height: 768, margin: null, compact: true },
  { name: 'mobile', width: 390, height: 844, margin: null, compact: true },
], process.env.ANNOTATION_LAYOUTS, 'name', 'ANNOTATION_LAYOUTS');
const themes = selectCaptureEntries([{ name: 'light' }, { name: 'dark' }], process.env.ANNOTATION_THEMES, 'name', 'ANNOTATION_THEMES');

async function browser(...args) {
  const { stdout } = await exec('phoenix-browser', ['--session', session, '--json', ...args], { maxBuffer: 8 * 1024 * 1024 });
  const response = JSON.parse(stdout);
  if (response.status !== 'success') throw new Error(response.error?.message ?? stdout);
  return response.result;
}

async function pillGeometry() {
  const result = await browser('eval', `(async()=>{
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    const pill=document.querySelector('.reaction-pill');
    const input=pill?.querySelector('textarea');
    const source=pill?.querySelector('.reaction-pill-source');
    const actions=pill?.querySelector('.reaction-pill-actions');
    return pill ? { ...pill.getBoundingClientRect().toJSON(),
      text:input?.value,
      inputWidth:input?.getBoundingClientRect().width,
      actionsBelow:actions && input && !input.closest('[hidden]') ? actions.getBoundingClientRect().top>=input.getBoundingClientRect().bottom-1 : null,
      sourceAbove:source && input && !input.closest('[hidden]') ? source.getBoundingClientRect().bottom<=input.getBoundingClientRect().top : null
    } : null;
  })()`);
  if (result.data?.kind !== 'json') throw new Error('Missing reaction geometry');
  return result.data.value;
}

async function ensureLadle() {
  try { if ((await fetch(base)).ok) return null; } catch { /* Start the local harness below. */ }
  if (process.env.LADLE_URL) throw new Error(`Ladle is unavailable at ${base}`);
  const child = spawn('pnpm', ['ladle'], { cwd: root, stdio: ['ignore', 'inherit', 'inherit'], detached: true });
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline && child.exitCode === null) {
    try { if ((await fetch(base)).ok) return child; } catch { /* Wait for the listening socket. */ }
    await new Promise(resolve => setTimeout(resolve, 250));
  }
  try { process.kill(-child.pid, 'SIGTERM'); } catch { /* Process already exited. */ }
  throw new Error('Ladle did not become ready');
}

function escape(value) {
  return String(value).replace(/[&<>"']/g, character => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[character]);
}

async function writeGallery(stories, captures) {
  const rows = themes.flatMap(theme => stories.map(story => {
    const cells = layouts.map(layout => {
      const capture = captures.find(item => item.id === story.id && item.theme === theme.name && item.layout === layout.name);
      return `<figure><figcaption>${layout.name} · ${layout.width} × ${layout.height} · composer ${Math.round(capture.composerHeight)}px (${Math.round(capture.composerHeight / layout.height * 100)}% of screen)</figcaption><a href="${escape(capture.file)}"><img loading="lazy" src="${escape(capture.file)}" width="${layout.width}" height="${layout.height}" alt="${escape(story.id)} ${layout.name} ${theme.name}"></a></figure>`;
    }).join('');
    const live = buildLadleStoryUrl(base, story.storyKey, { fixtureTheme: theme.name });
    return `<section data-theme="${theme.name}" data-state="${story.id}"><h2>${escape(story.id.replace(/^\d+-/, '').replaceAll('-', ' '))}</h2><a class="live" href="${escape(live)}" target="_blank" rel="noreferrer">Open live story ↗</a><div class="pair">${cells}</div></section>`;
  }));
  await writeFile(path.join(out, 'index.html'), `<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Annotation design states</title>
<style>
*{box-sizing:border-box}body{margin:0;background:#f0f2f5;color:#17212b;font:15px system-ui,sans-serif}header{position:sticky;top:0;z-index:2;background:#fffffff2;backdrop-filter:blur(12px);padding:16px 24px;border-bottom:1px solid #d4dbe3}h1{font-size:22px;margin:0 0 6px}header p{margin:0 0 12px;color:#526171}label{margin-right:18px}select{font:inherit;padding:5px}main{max-width:1560px;margin:auto;padding:16px 24px}section{position:relative;margin-bottom:24px;padding:18px;background:white;border:1px solid #d4dbe3;border-radius:12px}h2{margin:0 0 14px;text-transform:capitalize;font-size:18px}.live{position:absolute;right:18px;top:18px;color:#245fba}.pair{display:grid;grid-template-columns:repeat(auto-fit,minmax(320px,1fr));gap:20px;align-items:start}figure{margin:0;min-width:0}figcaption{font-size:12px;color:#526171;margin-bottom:8px}img{display:block;width:100%;height:auto;border:1px solid #d4dbe3;border-radius:6px}section[hidden]{display:none}@media(max-width:720px){.pair{grid-template-columns:1fr}main{padding:12px}.live{position:static;display:block;margin-bottom:12px}}
</style><header><h1>Annotation design states</h1><p>Production conversation components · generated ${new Date().toLocaleString('en-US', { timeZone: 'America/New_York' })} ET · click any screenshot for full resolution.</p>
<label>Theme <select id="theme">${themes.map(theme => `<option>${theme.name}</option>`).join('')}</select></label>
<label>State <select id="state"><option value="all">All states</option>${stories.map(story => `<option value="${story.id}">${escape(story.id.replace(/^\d+-/, '').replaceAll('-', ' '))}</option>`).join('')}</select></label></header><main>${rows.join('\n')}</main>
<script>const theme=document.querySelector('#theme'),state=document.querySelector('#state');function filter(){for(const section of document.querySelectorAll('main section'))section.hidden=section.dataset.theme!==theme.value||(state.value!=='all'&&section.dataset.state!==state.value)}theme.onchange=state.onchange=filter;filter();</script></html>`);
  await writeFile(path.join(out, 'captures.json'), JSON.stringify(captures, null, 2));
}

const server = await ensureLadle();
let cleaned = false;
async function cleanup() {
  if (cleaned) return;
  cleaned = true;
  await browser('close').catch(() => {});
  if (server) { try { process.kill(-server.pid, 'SIGTERM'); } catch { /* Already stopped. */ } }
}
process.once('SIGINT', () => { void cleanup().finally(() => process.exit(130)); });
process.once('SIGTERM', () => { void cleanup().finally(() => process.exit(143)); });
try {
  await mkdir(out, { recursive: true });
  const manifest = await (await fetch(new URL('meta.json', base))).json();
  const stories = selectCaptureEntries(Object.keys(manifest.stories).filter(key => key.startsWith('annotations--')).sort().map(storyKey => ({ storyKey, id: storyKey.slice('annotations--'.length) })), process.env.CAPTURE_STORIES, 'id', 'CAPTURE_STORIES');
  if (!stories.length) throw new Error('No annotation stories in the Ladle manifest');
  const captures = [];
  for (const theme of themes) for (const layout of layouts) {
    // A fresh browser per group: after about 75 story loads in one phoenix-browser session, stories
    // stop becoming ready. It also happens without annotations; plain Playwright does not stall, which
    // points at phoenix-browser or its CDP use. Root cause unknown (task 51012).
    await browser('close').catch(() => {});
    await browser('open', base);
    await browser('resize', String(layout.width), String(layout.height));
    for (const story of stories) {
      if (!/^[a-z0-9-]+$/.test(story.id)) throw new Error(`Invalid story id ${story.id}`);
      // A sent message is queued in storage and would reach the next story's transcript.
      await browser('eval', 'localStorage.clear()');
      await browser('console-clear');
      await browser('open', buildLadleStoryUrl(base, story.storyKey, { fixtureTheme: theme.name, ...(layout.pane ? { fixturePaneWidth: String(layout.pane) } : {}) }));
      await browser('wait', `html[data-annotation-design-ready="${story.id}"]`);
      const measurement = await browser('eval', `(()=>{const composer=document.querySelector('#input-area').getBoundingClientRect();return {composerHeight:composer.height,margin:document.querySelector('[data-conversation-margin]')?.dataset.conversationMargin??null,cards:document.querySelectorAll('.annotation-card').length,markers:document.querySelectorAll('.annotation-marker').length,extent:(()=>{const scroller=document.querySelector('#messages');return {vertical:Math.abs(scroller.scrollHeight-Math.max(scroller.clientHeight,scroller.querySelector('.virtual-transcript__inner').getBoundingClientRect().height)),horizontal:scroller.scrollWidth-scroller.clientWidth}})(),chip:(()=>{const chip=document.querySelector('.draft-annotation-chip');return chip && {text:chip.textContent,height:chip.getBoundingClientRect().height}})(),highlights:CSS.highlights?.get('phoenix-pending-annotations')?.size??0,overflow:document.documentElement.scrollWidth>innerWidth}})()`);
      if (measurement.data?.kind !== 'json') throw new Error('Missing screenshot geometry');
      const metrics = measurement.data.value;
      if (metrics.overflow || metrics.composerHeight <= 0) throw new Error(`Invalid geometry for ${story.id}: ${JSON.stringify(metrics)}`);
      const expectedNotes = { '05-one-annotation': 1, '06-several-annotations': 3, '07-long-comment': 1, '08-sending': 1, '09-failed-send': 1, '11-two-annotations': 2, '12-editing': 3, '13-after-delete': 2, '14-many-annotations': 8, '15-focused-annotation': 3, '16-same-line': 3, '17-dense-end': 8, '18-unrendered': 3, '19-popover': 3 }[story.id] ?? 0;
      const unplaced = story.id === '18-unrendered' ? 2 : 0;
      const groups = { '14-many-annotations': 3, '15-focused-annotation': 2, '16-same-line': 1, '17-dense-end': 4 }[story.id] ?? expectedNotes - unplaced;
      const expectedChip = expectedNotes ? `${expectedNotes} note${expectedNotes === 1 ? '' : 's'} attached` : null;
      const outOfView = metrics.chip?.text.match(/ · (\d+) out of view$/)?.[1];
      if (metrics.margin !== layout.margin) throw new Error(`Wrong margin for ${story.id} ${layout.name}: ${JSON.stringify(metrics)}`);
      if (!layout.compact && (metrics.extent.vertical > 1 || metrics.extent.horizontal > 0)) throw new Error(`The margin changed the scroll range for ${story.id} ${layout.name}: ${JSON.stringify(metrics)}`);
      if ((metrics.chip?.text.replace(/ · \d+ out of view$/, '') ?? null) !== expectedChip || (metrics.chip && metrics.chip.height < 44)
        || (layout.compact && outOfView) || (!layout.compact && unplaced && Number(outOfView) < unplaced)
        || metrics.cards !== (layout.margin === 'cards' ? expectedNotes - unplaced : 0) || metrics.markers !== (layout.margin === 'gutter' ? groups : 0)) throw new Error(`Wrong annotation tier for ${story.id} ${layout.name}: ${JSON.stringify(metrics)}`);
      if (story.id === '15-focused-annotation') {
        const result = await browser('eval', `(()=>{
          const ranges=[...(CSS.highlights.get('phoenix-focused-annotation')??[])];
          const expected='deterministic state patterns';
          const marker=document.querySelector('.annotation-source-marker.is-emphasized');
          const numbers=[...marker?.querySelectorAll('.annotation-source-number')??[]].map(number=>number.textContent);
          const card=document.querySelector('.annotation-card.is-emphasized');
          const item=card??document.querySelector('.annotation-marker > .is-emphasized')?.parentElement;
          const start=ranges[0]?.startContainer;
          const block=(start?.nodeType===Node.ELEMENT_NODE?start:start?.parentElement)?.closest('.agent-text-block');
          return {exact:ranges.length===1 && expected===ranges[0].toString(),number:numbers.length ? marker.querySelector('.annotation-source-number.is-emphasized')?.textContent : marker?.textContent,numbers,gutter:!!marker && !!block && marker.getBoundingClientRect().right<block.getBoundingClientRect().left,item:item?.getAttribute('aria-label')??null,near:!!item && !!ranges[0] && Math.abs(item.getBoundingClientRect().top-ranges[0].getClientRects()[0].top)<=69};
        })()`);
        const focus = result.data?.value;
        const focused = { cards: 'Edit annotation 2', gutter: 'Annotations 1, 2' }[layout.margin] ?? null;
        if (focus?.item !== focused || (focused && !focus.near) || (layout.margin !== 'gutter' && (!focus?.exact || focus.number !== '2' || focus.numbers.join() !== '1,2' || !focus.gutter))) throw new Error(`Source/card correspondence failed: ${JSON.stringify(focus)}`);
        metrics.focus = focus;
      }
      const sheetOnly = layout.margin === null;
      if (story.id === '14-many-annotations' && sheetOnly) {
        await browser('click', '.draft-annotation-chip');
        await browser('wait', '.annotation-sheet[open]');
      }
      if (story.id === '14-many-annotations' && sheetOnly) {
        const result = await browser('eval', `(async()=>{
          const heading=document.querySelector('.annotation-sheet-count');
          const scroller=document.querySelector('.annotation-sheet-scroller');
          await Promise.all(document.getAnimations().filter(animation=>animation.effect?.getTiming().iterations!==Infinity).map(animation=>animation.finished));
          const small=[...document.querySelectorAll('.annotation-sheet-edit, .annotation-sheet-action')].filter(target=>{const r=target.getBoundingClientRect();return r.width<44||r.height<44}).length;
          const fits=scroller.scrollHeight<=scroller.clientHeight+1;
          const before=heading.textContent;
          const updated=async(changed)=>{const deadline=Date.now()+5000;while(!changed() && Date.now()<deadline)await new Promise(requestAnimationFrame);};
          scroller.scrollTop=scroller.scrollHeight;
          if(!fits)await updated(()=>heading.textContent!==before);
          const after=heading.textContent;
          scroller.scrollTop=0;
          await updated(()=>heading.textContent===before);
          return {before,after,small,fits};
        })()`);
        const overflow = result.data?.value;
        if (!overflow?.before.includes('8 notes attached') || overflow.small || (overflow.fits
          ? /above|more below/.test(overflow.before + overflow.after)
          : !overflow.before.includes('more below') || !overflow.after.includes('above') || overflow.after.includes('more below'))) throw new Error(`Missing annotation overflow cues: ${JSON.stringify(overflow)}`);
        metrics.stackOverflow = overflow;
      }
      if (story.id === '02-selected' && !layout.compact) {
        const empty = await pillGeometry();
        if (!empty || empty.height > 64 || empty.actionsBelow) throw new Error('An empty floating reaction must remain one compact row');
      }
      if (story.id === '03-writing') {
        const before = await pillGeometry();
        if (!before || before.sourceAbove === false || before.inputWidth < before.width - 32) throw new Error('Reaction editor must use the full pill width when writing a long comment');
        if (before.sourceAbove === null && !before.actionsBelow) throw new Error('Floating reaction actions must sit together below a long comment');
        await browser('click', '[aria-label="Dismiss reaction"]');
        await browser('wait', '.reaction-pill-confirmation');
        const confirmation = await pillGeometry();
        if (!confirmation || confirmation.height > 64 || Math.abs(confirmation.top - before.top) > 1 || Math.abs(confirmation.width - before.width) > 1) throw new Error('Discard confirmation must collapse while retaining its top edge and width');
        await browser('click', '.reaction-pill-confirmation button:first-of-type');
        await browser('wait', '.reaction-pill-content:not([hidden]) textarea');
        const restored = await pillGeometry();
        if (!restored || restored.text !== before.text || Math.abs(restored.top - before.top) > 1 || Math.abs(restored.height - before.height) > 1) throw new Error('Keep must restore reaction text and geometry');
        if (!layout.compact) {
          await browser('type', '[aria-label="Your reaction"]', 'ok', '--clear');
          const short = await pillGeometry();
          if (!short || short.height > 64 || short.actionsBelow) throw new Error('A shortened reaction must return to one compact row');
          await browser('type', '[aria-label="Your reaction"]', before.text, '--clear');
          const expanded = await pillGeometry();
          if (!expanded || expanded.inputWidth < expanded.width - 32 || !expanded.actionsBelow) throw new Error('A restored long reaction must expand to full width again');
          metrics.reactionShrink = { short, expanded };
        }
        metrics.reaction = { before, confirmation, restored };
      }
      const logs = await browser('console', '--limit', '100');
      const errors = JSON.parse(logs.text).filter(entry => entry.level === 'error' && !(story.id === '09-failed-send' && entry.text.includes('Failed to send message:')));
      if (errors.length) throw new Error(`Unexpected console errors for ${story.id}: ${JSON.stringify(errors)}`);
      const file = `${story.id}--${layout.name}--${theme.name}.png`;
      await browser('screenshot', '--output', path.join(out, file));
      if (story.id === '12-editing' && sheetOnly) {
        const result = await browser('eval', `(async()=>{
          const settle=async(label)=>{const deadline=Date.now()+5000;while(document.activeElement?.getAttribute('aria-label')!==label && document.activeElement?.className!==label && Date.now()<deadline)await new Promise(requestAnimationFrame);await new Promise(requestAnimationFrame);await new Promise(requestAnimationFrame);return document.activeElement?.getAttribute('aria-label')??document.activeElement?.className;};
          document.querySelector('.annotation-editor .selection-dialog__apply').click();
          const row=await settle('Edit annotation 2');
          const dialogs=document.querySelectorAll('dialog[open]').length;
          document.querySelector('[aria-label="Remove annotation 2"]').click();
          const next=await settle('Edit annotation 3');
          document.querySelector('.annotation-sheet .selection-dialog__close').click();
          const chip=await settle('draft-annotation-chip');
          document.querySelector('.draft-annotation-chip').click();
          await settle('Edit annotation 1');
          document.querySelector('[aria-label="Remove annotation 1"]').click();
          await settle('Edit annotation 3');
          document.querySelector('[aria-label="Remove annotation 3"]').click();
          const emptied=await settle('selection-dialog__apply');
          document.querySelector('.annotation-sheet .selection-dialog__apply').click();
          const deadline=Date.now()+5000;while(document.activeElement?.id!=='message-input' && Date.now()<deadline)await new Promise(requestAnimationFrame);
          return {row,dialogs,next,chip,emptied,composer:document.activeElement?.id};
        })()`);
        const focus = result.data?.value;
        if (focus?.row !== 'Edit annotation 2' || focus.dialogs !== 1 || focus.next !== 'Edit annotation 3' || focus.chip !== 'draft-annotation-chip' || focus.emptied !== 'selection-dialog__apply' || focus.composer !== 'message-input') throw new Error(`Compact focus return failed: ${JSON.stringify(focus)}`);
        metrics.focusReturn = focus;
      }
      if (story.id === '14-many-annotations' && sheetOnly) {
        // Repeats each tap at a fixed point, hit-testing afresh, so only layout decides what it reaches.
        const result = await browser('eval', `(async()=>{
          const rows=()=>[...document.querySelectorAll('.annotation-sheet-row')];
          const live=()=>rows().filter(row=>!row.classList.contains('is-gone')).length;
          const positions=()=>JSON.stringify(rows().map(row=>row.getBoundingClientRect().top));
          const tap=(x,y,detail)=>{const target=document.elementFromPoint(x,y);for(const type of ['pointerdown','mousedown','pointerup','mouseup','click'])target.dispatchEvent(new (type.startsWith('pointer')?PointerEvent:MouseEvent)(type,{bubbles:true,cancelable:true,clientX:x,clientY:y,detail}));};
          const scroller=document.querySelector('.annotation-sheet-scroller');
          const count=rows().length;
          const outcomes=[];
          for(const [index,delay] of [[count-1,80],[0,400],[3,0],[1,250],[4,400],[2,0],[6,400],[5,400]]){
            scroller.scrollTop=index>3?scroller.scrollHeight:0;
            await new Promise(requestAnimationFrame);
            const button=rows()[index].querySelector('[aria-label^="Remove"]').getBoundingClientRect();
            const [x,y]=[button.left+button.width/2,button.top+button.height/2];
            const before=[live(),positions()];
            tap(x,y,1);
            await new Promise(resolve=>setTimeout(resolve,delay));
            tap(x,y,delay===400?1:2);
            await new Promise(requestAnimationFrame);await new Promise(requestAnimationFrame);
            outcomes.push({index,delay,removed:before[0]-live(),held:before[1]===positions()});
          }
          return {outcomes,open:!!document.querySelector('.annotation-sheet[open]'),sends:document.documentElement.dataset.productConversationFixtureSendCount??'0'};
        })()`);
        const taps = result.data?.value;
        if (taps?.outcomes?.length !== 8 || taps.outcomes.some(item => item.removed !== 1 || !item.held) || !taps.open || taps.sends !== '0') throw new Error(`Repeated taps reached another control: ${JSON.stringify(taps)}`);
        metrics.repeatedTaps = taps;
      }
      captures.push({ id: story.id, theme: theme.name, layout: layout.name, file, ...metrics });
      console.log(`✓ ${story.id} · ${layout.name} · ${theme.name} · composer ${Math.round(metrics.composerHeight)}px`);
    }
  }
  await writeGallery(stories, captures);
  console.log(`Gallery: ${path.join(out, 'index.html')}`);
  console.log(`Open in Ladle: ${new URL(`/@fs/${out.replaceAll('\\', '/')}/index.html`, base).href}`);
} finally {
  await cleanup();
}
