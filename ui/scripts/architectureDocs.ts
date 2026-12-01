import { createHash } from 'node:crypto';
import { execFile } from 'node:child_process';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { Plugin } from 'vite';
import { loadEvidence, validateEvidenceLinks, type EvidenceCard } from './architectureEvidence';

const DOCS = [
  { name: 'physical', title: 'Physical layout & ownership', summary: 'Containers group physical or logical resources; arrows label references and operations, not filesystem containment. Grey: persisted records. Solid ink: allocated resources. Dashed grey: dormant repository Foundation. Legacy Project remains labeled explicitly.' },
  { name: 'runtime', title: 'Code & runtime system', summary: 'How Phoenix fits together: code owners and runtime exchanges, not workflow steps or a complete import graph. Heavy outlines: event/effect core. Dashed boxes: external services. Dashed type-dependency arrow: shared code, not runtime traffic.' },
] as const;
export const ARCHITECTURE_DOC_URL_ID = 'virtual:architecture-doc-url';
const RESOLVED_ID = `\0${ARCHITECTURE_DOC_URL_ID}`;
const digest = (content: string) => createHash('sha256').update(content).digest('hex').slice(0, 16);
const escapeHtml = (value: string) => value.replace(/[&<>"']/g, (char) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[char]!);

export function renderD2(source: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const child = execFile(process.execPath, [fileURLToPath(new URL('./renderD2.mjs', import.meta.url))],
      { timeout: 30_000, maxBuffer: 8 * 1024 * 1024 }, (error, stdout, stderr) => {
        if (error) reject(new Error(`D2 rendering failed: ${stderr || error.message}`));
        else resolve(stdout);
      });
    child.stdin?.on('error', reject);
    child.stdin?.end(source);
  });
}

type BuildIdentity = { revision: string | null; dirty: boolean };

// D2 0.1.33 links only the edge label, not the connection path.
export function linkDiagramFlows(svg: string): string {
  const connection = /<path\b[^>]*class="connection\s[^"]*"[^>]*\/>/g;
  const result = svg.replace(/<g class="([^"]+)">((?:(?!<g\b|<\/g>)[\s\S])*)<\/g>/g, (group, id: string, content: string) => {
    const paths = [...content.matchAll(connection)];
    if (!paths.length) return group;
    const anchor = content.match(/<a\b[^>]*href="(#evidence-[^"]+)"[^>]*>/);
    if (!anchor) throw new Error(`Diagram flow has no evidence link: ${Buffer.from(id, 'base64').toString()}`);
    const label = [...content.matchAll(/<text\b[^>]*>([\s\S]*?)<\/text>/g)]
      .map((match) => match[1]!.replace(/<[^>]*>/g, '')).join(' ');
    const hitAreas = paths.map(([path]) => {
      const geometry = path.match(/\bd="([^"]+)"/)?.[1];
      if (!geometry) throw new Error('Diagram connection has no path geometry');
      return `<path class="flow-hit" d="${geometry}" fill="none" stroke="transparent" stroke-width="14" vector-effect="non-scaling-stroke" pointer-events="stroke"/>`;
    }).join('');
    const contents = content.replace(/<a\b[^>]*>|<\/a>/g, '');
    return `<g class="${id}"><a class="flow-link" href="${anchor[1]}" aria-label="Flow: ${label.replaceAll('"', '&quot;')}"><title>Flow: ${label} — open evidence</title>${hitAreas}${contents}</a></g>`;
  });
  const count = [...svg.matchAll(connection)].length;
  if ((result.match(/class="flow-link"/g)?.length ?? 0) !== count) throw new Error('Not every diagram connection has an evidence hit area');
  return result;
}

function evidenceNotice(identity: BuildIdentity): string {
  return `${identity.dirty ? 'Uncommitted build: GitHub links show the base revision, not these local changes; line links are deliberately omitted.' : identity.revision ? 'GitHub links are pinned to this UI build’s source revision.' : 'No source revision is available; anchors are shown without GitHub links.'} Anchor existence is checked during build; semantic correctness still requires review. Tests listed here are source references, not a claim that they passed.`;
}

function renderEvidence(cards: EvidenceCard[], identity: BuildIdentity): string {
  const indexed = cards.map(({ id, title }) => `<a href="#evidence-${id}">${escapeHtml(title)}</a>`).join('');
  const content = cards.map((card) => {
    const groups = (['implementation', 'tests', 'contracts'] as const).map((kind) => {
      const links = card[kind].map((anchor) => {
        const label = `${escapeHtml(anchor.path)} :: ${escapeHtml(anchor.symbol)}`;
        const url = identity.revision ? `https://github.com/scottopell/phoenix-ide/blob/${encodeURIComponent(identity.revision)}/${anchor.path.split('/').map(encodeURIComponent).join('/')}#L${anchor.line}` : null;
        // A dirty checkout's resolved line numbers cannot be claimed against its base commit.
        const href = identity.dirty && url ? url.split('#')[0] : url;
        const lines = anchor.excerpt.text.split('\n');
        const excerpt = lines.map((line, index) => `${anchor.excerpt.startLine + index} | ${line}`).join('\n');
        return `<li><details class="source-excerpt"><summary><code>${label}</code></summary><p class="source-range">Excerpt from this build · lines ${anchor.excerpt.startLine}–${anchor.excerpt.startLine + lines.length - 1}</p><pre><code>${escapeHtml(excerpt)}</code></pre>${href ? `<a href="${href}" target="_blank" rel="noopener noreferrer">GitHub · ${identity.dirty ? 'base revision' : 'build revision'}</a><p class="source-range">If preview blocks new tabs, use the link’s context menu to open it.</p>` : ''}</details></li>`;
      }).join('');
      return `<h4>${kind === 'tests' ? 'Corroborating tests (not executed by this page)' : kind === 'contracts' ? 'Intended behavior / contracts' : 'Implementation'}</h4>${links ? `<ul class="evidence-links">${links}</ul>` : '<p>No corroborating anchor recorded.</p>'}`;
    }).join('');
    return `<aside class="evidence-panel evidence-card" id="evidence-${card.id}" tabindex="-1" aria-labelledby="title-${card.id}"><header class="evidence-heading"><h3 id="title-${card.id}">${escapeHtml(card.title)}</h3><a class="close-evidence" href="#workspace" aria-label="Close evidence panel">Close ×</a></header><p>${escapeHtml(card.claim)}</p><p><strong>Qualification:</strong> ${escapeHtml(card.qualification)}</p><p class="source-range">Select a source below to read its excerpt in this panel.${identity.dirty ? ' Excerpts include local changes; GitHub links show the base revision.' : ''}</p>${groups}<details class="source-notice"><summary>Source / verification limits</summary><p>${evidenceNotice(identity)}</p></details><a href="#evidence">All evidence</a></aside>`;
  }).join('');
  return `<aside class="evidence-panel" id="evidence" tabindex="-1" aria-labelledby="evidence-title"><header class="evidence-heading"><h3 id="evidence-title">Sources &amp; evidence</h3><a class="close-evidence" href="#workspace" aria-label="Close evidence panel">Close ×</a></header><p>Select a component, flow line, or flow label to inspect its evidence here. This panel overlays the map without resetting its pan position.</p><nav aria-label="Evidence index">${indexed}</nav><p class="source-notice">${evidenceNotice(identity)}</p></aside>${content}`;
}

export async function renderArchitectureArtifacts(
  sourceDir: string,
  identity: BuildIdentity,
  render: (source: string) => Promise<string> = renderD2,
) {
  const evidence = await loadEvidence(sourceDir);
  const notes = await readFile(resolve(sourceDir, 'README.md'), 'utf8');
  const brief = await readFile(resolve(sourceDir, 'MAINTAIN.md'), 'utf8');
  const notesUrl = `/assets/architecture-evidence-notes-${digest(notes)}.md`;
  const briefUrl = `/assets/architecture-maintenance-${digest(brief)}.md`;
  const evidenceJson = JSON.stringify(evidence, null, 2);
  const evidenceUrl = `/assets/architecture-evidence-${digest(evidenceJson)}.json`;
  const docs = await Promise.all(DOCS.map(async (doc) => {
    const source = await readFile(resolve(sourceDir, `${doc.name}.d2`), 'utf8');
    let svg: string;
    try { svg = await render(source); }
    catch (error) { throw new Error(`Could not render docs/architecture/${doc.name}.d2: ${String(error)}`); }
    validateEvidenceLinks(svg, evidence);
    const exportSvg = svg.replace(/<a\b[^>]*>/g, '<g>').replace(/<\/a>/g, '</g>');
    return {
      ...doc, svg: linkDiagramFlows(svg), exportSvg, source,
      svgUrl: `/assets/architecture-${doc.name}-${digest(exportSvg)}.svg`,
      sourceUrl: `/assets/architecture-${doc.name}-${digest(source)}.d2`,
    };
  }));
  const cards = docs.map(({ name, title, summary, svg, svgUrl, sourceUrl }) => `<section class="diagram-panel panel-${name}" aria-labelledby="${name}"><header class="diagram-heading"><h2 id="${name}">${title}</h2><nav aria-label="${title} files"><a href="${svgUrl}">SVG export (diagram only)</a><a href="${sourceUrl}" download="${name}.d2">D2</a><a href="#evidence">Sources &amp; evidence</a></nav></header><input class="overview" type="checkbox" id="overview-${name}" checked><label for="overview-${name}">Overview</label><span class="hint">Scroll to pan · pinch to zoom with your browser · click components or flow lines for sources</span><div class="diagram" tabindex="0" role="region" aria-label="${title}">${svg}</div><details class="key"><summary>Reading key</summary><p>${summary}</p></details></section>`).join('');
  const buildLabel = identity.revision ? `${escapeHtml(identity.revision)}${identity.dirty ? ' + working-tree changes' : ''}` : 'Build revision unavailable';
  const page = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Phoenix · Current architecture</title><style>
:root{color-scheme:light;font:14px/1.4 -apple-system,BlinkMacSystemFont,"Helvetica Neue",Arial,sans-serif;color:#181818;background:#fff}*{box-sizing:border-box}body{margin:0;padding:8px 12px}a{color:#181818;text-decoration-thickness:1px;text-underline-offset:2px}a,code{overflow-wrap:anywhere}a:focus-visible,input:focus-visible,summary:focus-visible,.diagram:focus-visible{outline:2px solid #181818;outline-offset:2px}h1{font-size:20px;letter-spacing:-.4px;margin:0}h2{font-size:14px;margin:0}h3{font-size:17px;margin:0 0 4px}h4{font-size:13px;margin:10px 0 2px}p{margin:4px 0 8px;max-width:110ch}nav{display:flex;gap:12px;flex-wrap:wrap}.masthead,.diagram-heading{display:flex;justify-content:space-between;align-items:baseline;gap:8px;flex-wrap:wrap}.masthead{padding-bottom:5px;border-bottom:2px solid #181818}.masthead nav{font-size:13px}.intro{font-size:12px;color:#555;margin:4px 0 7px}.view-label{display:inline-block;padding:3px 12px 4px 2px;font-weight:600}.view-choice{accent-color:#181818;margin:0 4px 0 0}.diagram-panel{display:none;margin:0}.view-choice:checked+.view-label{text-decoration:underline;text-decoration-thickness:2px;text-underline-offset:5px}#view-physical:checked~.panel-physical,#view-runtime:checked~.panel-runtime{display:block}.diagram-heading{border-top:1px solid #999;padding:5px 0 3px}.diagram-heading nav{font-size:12px}.overview{accent-color:#181818;margin:0 4px 4px 0}.overview+label{font-size:12px}.hint{font-size:12px;color:#555;margin-left:14px}.diagram{overflow:auto;width:100%;height:calc(100svh - 155px);min-height:320px;border:1px solid #999;background:#fff}.diagram>svg{display:block;max-width:none}.overview:checked~.diagram>svg{width:100%;height:auto}.key{font-size:12px;margin:3px 0 10px}.key p{color:#555}summary,label,input{cursor:pointer}.boundaries{border-top:1px solid #999;padding:12px 0;margin:12px 0 0}.evidence-panel{display:none;position:fixed;z-index:10;inset:0 0 0 auto;width:min(440px,45vw);overflow:auto;overscroll-behavior:contain;background:#fff;border-left:2px solid #181818;padding:0 12px 12px}.evidence-panel:target{display:block}.evidence-heading{position:sticky;top:0;background:#fff;display:flex;align-items:baseline;justify-content:space-between;gap:12px;border-bottom:2px solid #181818;padding:10px 0 6px;margin-bottom:8px}.evidence-heading h3{font-size:15px}.close-evidence{white-space:nowrap;font-size:13px}.source-notice{font-size:12px;color:#555;margin:12px 0}#evidence nav{display:grid;gap:6px}.diagram .flow-link{cursor:pointer}.diagram .flow-link:hover .connection,.diagram .flow-link:focus .connection{stroke-width:4!important}.diagram .flow-link:focus{outline:none}.diagram .flow-link:focus .flow-hit{stroke:#999;stroke-opacity:.25}.source-excerpt pre{font:11px/1.45 ui-monospace,SFMono-Regular,Menlo,monospace;white-space:pre;overflow:auto;background:#f4f4f4;border:1px solid #ccc;padding:6px;margin:5px 0}.source-excerpt pre code{overflow-wrap:normal}.source-range{font-size:12px;color:#555;margin:6px 0}.evidence-links{margin:0;padding-left:20px}.evidence-links li{margin:2px 0;font-size:12px}footer{border-top:1px solid #999;padding:8px 0;font-size:12px;color:#555}details.build{font-size:12px;margin:6px 0}.build code{font-family:ui-monospace,monospace;font-size:11px}.boundaries ul{margin:6px 0;padding-left:20px}@media(max-width:700px){.evidence-panel{inset:auto 0 0;width:100%;height:60svh;border-left:0;border-top:2px solid #181818}body{padding:6px}.hint{display:block;margin:0 0 4px}.diagram{height:calc(100svh - 210px)}.masthead nav{gap:8px}.diagram-heading{align-items:flex-start}.diagram-heading h2{max-width:55%}}@media print{.evidence-panel{display:block;position:static;width:auto;height:auto;border:0;padding:8px 0}.evidence-heading{position:static}.close-evidence{display:none}.diagram-panel{display:block}.diagram{height:auto;overflow:visible}.diagram>svg{width:100%;height:auto}}
</style></head><body id="workspace">
<header class="masthead"><h1>Phoenix / architecture</h1><nav aria-label="Document"><a href="/about">About</a><a href="#evidence">Evidence</a><a href="${notesUrl}">Notes</a><a href="${briefUrl}">Maintenance</a><a href="${evidenceUrl}">JSON</a></nav></header>
<p class="intro">Current implementation · Code &amp; runtime + physical composition · not a target-state design</p>
<input class="view-choice" type="radio" name="diagram-view" id="view-runtime" checked><label class="view-label" for="view-runtime">Code &amp; runtime</label><input class="view-choice" type="radio" name="diagram-view" id="view-physical"><label class="view-label" for="view-physical">Physical</label>
${cards}<details class="build"><summary>Build &amp; scope</summary><p>UI source <code>${buildLabel}</code>. Diagrams and exact D2 sources are bundled with this build, not fetched from the latest repository. This is not a live resource inventory.</p><p>Ordinary creation bypasses legacy Project. One WorkScope environment represents one allocated worktree or an unowned directory, not a composed root. Context continuation preserves ProductConversation and WorkScope; approval’s Compact and continue composes this same-scope continuation.</p></details>${renderEvidence(evidence, identity)}<section class="boundaries" aria-labelledby="boundaries"><h2 id="boundaries">Important boundaries</h2><ul><li>Server paths belong to the Phoenix host, which may differ from the browser’s machine.</li><li>Source checkout and allocated worktree are distinct. Ordinary Git-backed creation pins the default branch, not the source working tree’s edits.</li><li>Creation reservations retain an ownership token; published scopes retain separate worktree identity/fingerprint records. They are not one unified member-resource model.</li><li>Explore children are read-only; Work children are write-capable. Both still accept starting-directory overrides. A cwd is not a filesystem sandbox.</li><li>Work Bash and stdio MCP servers receive explicit allow-listed child environments rather than inheriting server secrets; automation Chromium launches are owner-bound to the Phoenix process.</li><li>Close is a stateless, re-runnable inspect-then-retire loop across user routes, Coordinator, and self-close (ignored/build paths block; no discard override). Startup reconciliation and About → Disk do not reclaim worktrees; dormant GitRepository tables are inactive.</li></ul></section>
<footer>Authored sources: <code>docs/architecture/physical.d2</code> and <code>runtime.d2</code>. Evidence and maintenance: <a href="${notesUrl}">reading notes</a> and <a href="${briefUrl}">maintenance brief</a>. D2 renders during development/build only; no compiler ships in this page.</footer></body></html>`;
  const pageUrl = `/assets/architecture-${digest(page)}.html`;
  const files = new Map<string, { content: string; type: string }>([[pageUrl, { content: page, type: 'text/html; charset=utf-8' }]]);
  files.set(notesUrl, { content: notes, type: 'text/plain; charset=utf-8' });
  files.set(briefUrl, { content: brief, type: 'text/plain; charset=utf-8' });
  files.set(evidenceUrl, { content: evidenceJson, type: 'application/json' });
  for (const doc of docs) {
    files.set(doc.svgUrl, { content: doc.exportSvg, type: 'image/svg+xml' });
    files.set(doc.sourceUrl, { content: doc.source, type: 'text/plain; charset=utf-8' });
  }
  const watchPaths = ['physical.d2', 'runtime.d2', 'evidence.json', 'README.md', 'MAINTAIN.md'].map((name) => resolve(sourceDir, name));
  for (const card of evidence) for (const anchor of [...card.implementation, ...card.contracts, ...card.tests]) watchPaths.push(resolve(sourceDir, '../..', anchor.path));
  return { pageUrl, files, watchPaths };
}

export function architectureDocsPlugin(render: (source: string) => Promise<string> = renderD2): Plugin {
  let sourceDir: string;
  let identity: BuildIdentity;
  let snapshot: ReturnType<typeof renderArchitectureArtifacts> | undefined;
  const watchedPaths = new Set<string>();
  const generate = () => {
    if (snapshot) return snapshot;
    const pending = renderArchitectureArtifacts(sourceDir, identity, render).then((result) => {
      result.watchPaths.forEach((path) => watchedPaths.add(path));
      return result;
    });
    snapshot = pending;
    void pending.catch(() => { if (snapshot === pending) snapshot = undefined; });
    return pending;
  };
  return {
    name: 'architecture-docs',
    configResolved(config) {
      sourceDir = resolve(config.root, '../docs/architecture');
      identity = {
        revision: JSON.parse(String(config.define?.__PHOENIX_UI_SOURCE__ ?? 'null')) as string | null,
        dirty: config.define?.__PHOENIX_UI_SOURCE_DIRTY__ === 'true',
      };
    },
    resolveId(id) { return id === ARCHITECTURE_DOC_URL_ID ? RESOLVED_ID : null; },
    async load(id) { return id === RESOLVED_ID ? `export default ${JSON.stringify((await generate()).pageUrl)};` : null; },
    async buildStart() {
      const result = await generate();
      result.watchPaths.forEach((path) => this.addWatchFile(path));
    },
    async generateBundle() {
      const { files } = await generate();
      for (const [url, file] of files) this.emitFile({ type: 'asset', fileName: url.slice(1), source: file.content });
    },
    configureServer(server) {
      server.watcher.add(sourceDir);
      server.middlewares.use(async (req, res, next) => {
        if (!req.url?.startsWith('/assets/architecture-')) return next();
        try {
          const { files } = await generate();
          const file = files.get(req.url.split('?')[0]!);
          if (!file) { res.statusCode = 404; res.end('Architecture asset not found'); return; }
          res.setHeader('Content-Type', file.type);
          res.setHeader('Cache-Control', 'no-store');
          res.end(req.method === 'HEAD' ? undefined : file.content);
        } catch (error) { next(error as Error); }
      });
    },
    async handleHotUpdate({ file, server, modules }) {
      if (file.startsWith(`${sourceDir}/`) || watchedPaths.has(file)) {
        snapshot = undefined;
        identity = { ...identity, dirty: true };
        const module = server.moduleGraph.getModuleById(RESOLVED_ID);
        if (module) server.moduleGraph.invalidateModule(module);
        server.ws.send({ type: 'full-reload' });
      }
      return modules;
    },
  };
}
