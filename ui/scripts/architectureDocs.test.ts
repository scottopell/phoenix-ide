import { execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises';
import { createServer as createHttpServer, get } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { inflateSync } from 'node:zlib';
import { createServer, type HmrContext, type ResolvedConfig } from 'vite';
import { afterEach, describe, expect, it } from 'vitest';
import { architectureDocsPlugin, linkDiagramFlows, renderArchitectureArtifacts } from './architectureDocs';
import { loadEvidence } from './architectureEvidence';

const clean = { revision: 'abc123', dirty: false };
const svg = '<svg xmlns="http://www.w3.org/2000/svg"><a href="#evidence-scope"><text>Scope</text></a></svg>';
const render = async () => svg;
const evidence = [{
  id: 'scope',
  title: 'Scope & ownership',
  claim: 'A scope has an owner.',
  qualification: 'This is a fixture.',
  implementation: [{ path: 'src/scope.rs', symbol: 'ScopeRecord' }],
  contracts: [{ path: 'specs/scope.md', symbol: 'REQ-SCOPE-001' }],
  tests: [{ path: 'src/scope.rs', symbol: 'scope_is_owned' }],
}];

type Fixture = { root: string; docs: string };
const roots: string[] = [];

async function fixture(): Promise<Fixture> {
  const root = await mkdtemp(join(tmpdir(), 'architecture-docs-'));
  roots.push(root);
  const docs = join(root, 'docs', 'architecture');
  await mkdir(docs, { recursive: true });
  await mkdir(join(root, 'src'));
  await mkdir(join(root, 'specs'));
  await Promise.all([
    writeFile(join(docs, 'physical.d2'), 'scope: physical\n'),
    writeFile(join(docs, 'runtime.d2'), 'scope: runtime\n'),
    writeFile(join(docs, 'README.md'), 'Reading notes\n'),
    writeFile(join(docs, 'MAINTAIN.md'), 'Maintenance brief\n'),
    writeFile(join(docs, 'evidence.json'), JSON.stringify(evidence)),
    writeFile(join(root, 'src', 'scope.rs'), 'struct ScopeRecord;\nfn scope_is_owned() {}\n'),
    writeFile(join(root, 'specs', 'scope.md'), '# REQ-SCOPE-001\n'),
  ]);
  return { root, docs };
}

afterEach(async () => {
  await Promise.all(roots.splice(0).map((root) => rm(root, { recursive: true, force: true })));
});

describe('architecture docs artifacts', () => {
  it('ships the real code/runtime map instead of lifecycle workflows, with evidence on every authored flow', async () => {
    const docs = join(process.cwd(), '../docs/architecture');
    const { pageUrl, files } = await renderArchitectureArtifacts(docs, clean, async (source) =>
      execFileSync(process.execPath, ['scripts/renderD2.mjs'], {
        input: source, encoding: 'utf8', timeout: 30_000, maxBuffer: 8 * 1024 * 1024,
      }));
    const page = files.get(pageUrl)!.content;
    // Happy DOM cannot parse the D2 font stylesheet's CDATA; real-engine coverage keeps it intact.
    const document = new DOMParser().parseFromString(page.replace(/<style\b[^>]*>[\s\S]*?<\/style>/g, ''), 'text/html');
    expect(document.querySelector('label[for="view-runtime"]')?.textContent).toBe('Code & runtime');
    expect(document.querySelector('#view-runtime')?.hasAttribute('checked')).toBe(true);
    expect(document.querySelector('#view-lifecycle')).toBeNull();
    expect(document.querySelector('.panel-runtime')?.textContent).toContain('TransitionResult');
    expect(document.querySelector('.panel-runtime')?.textContent).toContain('ToolRegistryExecutor');
    expect(document.querySelector('#evidence-runtime-resources')).not.toBeNull();
    expect([...files.keys()].some((url) => url.includes('architecture-lifecycle-'))).toBe(false);
    for (const name of ['physical', 'runtime']) {
      const source = [...files].find(([url]) => url.includes(`architecture-${name}-`) && url.endsWith('.d2'))![1].content;
      const flows = [...source.matchAll(/^[\w.]+\s+(?:<->|->)\s+[\w.]+:/gm)];
      const panel = document.querySelector(`.panel-${name}`)!;
      expect(flows.length).toBeGreaterThan(0);
      expect(panel.querySelectorAll('a.flow-link')).toHaveLength(flows.length);
      for (const link of panel.querySelectorAll('svg a[href]')) {
        const href = link.getAttribute('href')!;
        expect(document.querySelector(href), href).not.toBeNull();
        expect(link.querySelector('a')).toBeNull();
      }
      expect(panel.querySelectorAll('a.flow-link > path.flow-hit')).toHaveLength(flows.length);
    }
  }, 30_000);

  it('emits every local page reference as a build artifact and links inline evidence to a card', async () => {
    const { docs, root } = await fixture();
    const { pageUrl, files, watchPaths } = await renderArchitectureArtifacts(docs, clean, render);
    const page = files.get(pageUrl)?.content;
    expect(page).toBeDefined();
    expect(files.size).toBe(8); // HTML, 2 SVGs, 2 D2 sources, notes, brief, evidence JSON
    expect([...files.keys()]).toEqual(expect.arrayContaining([pageUrl]));
    expect(watchPaths).toContain(join(root, 'src', 'scope.rs'));
    expect(watchPaths).toContain(join(root, 'specs', 'scope.md'));

    const document = new DOMParser().parseFromString(page!, 'text/html');
    for (const element of document.querySelectorAll('[href]')) {
      const href = element.getAttribute('href')!;
      if (href.startsWith('/assets/')) expect(files.has(href), `Missing artifact: ${href}`).toBe(true);
      if (href.startsWith('#')) expect(document.getElementById(href.slice(1)), `Missing fragment: ${href}`).not.toBeNull();
    }
    expect(document.querySelectorAll('.diagram a[href="#evidence-scope"]')).toHaveLength(2);
    expect([...files.keys()].filter((url) => url.endsWith('.svg'))).toHaveLength(2);
    for (const [url, artifact] of files) {
      if (!url.endsWith('.svg')) continue;
      const exported = new DOMParser().parseFromString(artifact.content, 'image/svg+xml');
      expect(exported.querySelectorAll('a'), `${url} must not contain navigation links`).toHaveLength(0);
      expect(exported.querySelectorAll('g text')).toHaveLength(1);
      expect(artifact.content).not.toContain('#evidence-scope');
    }
    expect(document.querySelector('#evidence-scope h3')?.textContent).toBe('Scope & ownership');
    expect(document.querySelector('nav[aria-label="Evidence index"] a')?.getAttribute('href')).toBe('#evidence-scope');
    expect(page).toContain('src/scope.rs :: ScopeRecord');
    expect(page).toContain('specs/scope.md :: REQ-SCOPE-001');
  });

  it('opens evidence in labelled, closeable fragment panels rather than below the map', async () => {
    const { docs } = await fixture();
    const { pageUrl, files } = await renderArchitectureArtifacts(docs, clean, render);
    const page = files.get(pageUrl)!.content;
    const document = new DOMParser().parseFromString(page, 'text/html');
    const panels = document.querySelectorAll('aside.evidence-panel[tabindex="-1"]');
    expect(panels).toHaveLength(2);
    for (const panel of panels) {
      expect(document.getElementById(panel.getAttribute('aria-labelledby')!)?.textContent).toBeTruthy();
      expect(panel.querySelector('.close-evidence')?.getAttribute('href')).toBe('#workspace');
    }
    expect(document.getElementById('workspace')).not.toBeNull();
    expect(document.querySelector('#evidence-scope .source-notice')?.textContent).toContain('source references, not a claim');
    expect(page).toContain('.evidence-panel:target{display:block}');
    expect(page).toContain('position:fixed');
    expect(page).toContain('height:60svh');
    expect(document.querySelectorAll('script')).toHaveLength(0);
  });

  it('embeds bounded, line-numbered source excerpts as inert text for sandbox preview', async () => {
    const { root, docs } = await fixture();
    await writeFile(join(root, 'src/scope.rs'), Array.from({ length: 100 }, (_, index) => index === 50
      ? 'pub struct ScopeRecord { html: "<script>alert(1)</script>" }'
      : index === 80 ? 'fn scope_is_owned() {}' : `// surrounding line ${index + 1}`).join('\n'));
    const { pageUrl, files } = await renderArchitectureArtifacts(docs, { ...clean, dirty: true }, render);
    const anchor = (await loadEvidence(docs))[0]!.implementation[0]!;
    expect(anchor.excerpt.startLine).toBe(48);
    expect(anchor.excerpt.text.split('\n')).toHaveLength(25);
    const document = new DOMParser().parseFromString(files.get(pageUrl)!.content, 'text/html');
    const source = document.querySelector('.source-excerpt')!;
    expect(source.querySelector('summary')?.textContent).toContain('src/scope.rs :: ScopeRecord');
    expect(source.querySelector('pre')?.textContent).toContain('51 | pub struct ScopeRecord { html: "<script>alert(1)</script>" }');
    expect(source.querySelector('pre')?.textContent).not.toContain('surrounding line 73');
    expect(document.querySelectorAll('script')).toHaveLength(0);
    expect(source.querySelector('a')?.textContent).toContain('base revision');
    expect(source.querySelector('a')?.getAttribute('href')).not.toContain('#L');
  });

  it('rejects a flow without a rendered evidence label instead of silently leaving it unclickable', () => {
    expect(() => linkDiagramFlows('<svg><g class="edge"><path d="M 0 0 L 10 10" class="connection stroke-N1"/></g></svg>'))
      .toThrow('Diagram flow has no evidence link');
  });

  it('uses native controls and scrolling without restricting browser zoom', async () => {
    const { docs } = await fixture();
    const result = await renderArchitectureArtifacts(docs, clean, render);
    const page = result.files.get(result.pageUrl)!.content;
    const document = new DOMParser().parseFromString(page, 'text/html');
    expect(document.querySelector('meta[name="viewport"]')?.getAttribute('content'))
      .toBe('width=device-width,initial-scale=1');
    expect(document.querySelector('#view-runtime')?.hasAttribute('checked')).toBe(true);
    expect(document.querySelectorAll('input[name="diagram-view"]')).toHaveLength(2);
    expect(document.querySelectorAll('.overview[checked]')).toHaveLength(2);
    expect(document.querySelectorAll('.diagram[tabindex="0"]')).toHaveLength(2);
    expect(document.querySelectorAll('script, [onwheel], [ontouchmove], [ongesturechange]')).toHaveLength(0);
    expect(page).toContain('overflow:auto');
    expect(page).not.toMatch(/user-scalable|maximum-scale|touch-action|preventDefault|border-radius/);
  });

  it('renders with bundled IBM Plex font bytes and explicit intrinsic dimensions', () => {
    const result = execFileSync(process.execPath, ['scripts/renderD2.mjs'], {
      input: 'scope: WorkScope {link: "#evidence-scope"}\nchild: transcript\nscope -> child: reference {link: "#evidence-scope"}\n', encoding: 'utf8', timeout: 15_000,
    });
    const document = new DOMParser().parseFromString(result, 'image/svg+xml');
    const svg = document.documentElement;
    expect(Number(svg.getAttribute('width'))).toBeGreaterThan(0);
    expect(Number(svg.getAttribute('height'))).toBeGreaterThan(0);
    const embeddedFonts = [...result.matchAll(/base64,([A-Za-z0-9+/=]+)/g)]
      .map((match) => Buffer.from(match[1], 'base64'));
    expect(embeddedFonts.length).toBeGreaterThan(0);
    const names = embeddedFonts.flatMap((bytes) => {
      expect(bytes.subarray(0, 4).toString()).toBe('wOFF');
      const tables: string[] = [];
      for (let i = 0; i < bytes.readUInt16BE(12); i++) {
        const entry = 44 + i * 20;
        if (bytes.subarray(entry, entry + 4).toString() !== 'name') continue;
        const offset = bytes.readUInt32BE(entry + 4);
        const length = bytes.readUInt32BE(entry + 8);
        const table = bytes.subarray(offset, offset + length);
        const decoded = length < bytes.readUInt32BE(entry + 12) ? inflateSync(table) : table;
        tables.push(decoded.toString('latin1').replaceAll('\u0000', ''));
      }
      return tables;
    });
    expect(names.join('\n')).toContain('IBM Plex Sans');
    expect(result).not.toMatch(/fill: (blue|purple);|stroke="#(DEE1EB|2E3346)"/);
    // Happy DOM's XML parser rejects D2's stylesheet CDATA.
    const linked = new DOMParser().parseFromString(linkDiagramFlows(result).replace(/<style\b[^>]*>[\s\S]*?<\/style>/g, ''), 'image/svg+xml');
    expect(linked.querySelector('parsererror')).toBeNull();
    expect(linked.querySelectorAll('a.flow-link')).toHaveLength(1);
    expect(linked.querySelector('a.flow-link')?.getAttribute('href')).toBe('#evidence-scope');
    expect(linked.querySelector('a.flow-link')?.getAttribute('aria-label')).toBe('Flow: reference');
    expect(linked.querySelector('a.flow-link > path.connection')).not.toBeNull();
    expect(linked.querySelector('a.flow-link > path.flow-hit')?.getAttribute('vector-effect')).toBe('non-scaling-stroke');
    expect(linked.querySelectorAll('a a')).toHaveLength(0);
  }, 20_000);

  it('changes hashed URLs with source, notes, and evidence content', async () => {
    const { docs } = await fixture();
    const first = await renderArchitectureArtifacts(docs, clean, render);
    await writeFile(join(docs, 'physical.d2'), 'scope: altered physical\n');
    const changedSource = await renderArchitectureArtifacts(docs, clean, render);
    expect(changedSource.pageUrl).not.toBe(first.pageUrl);
    expect([...changedSource.files.keys()].filter((url) => url.endsWith('.d2')))
      .not.toEqual([...first.files.keys()].filter((url) => url.endsWith('.d2')));
    await writeFile(join(docs, 'README.md'), 'Revised reading notes\n');
    const changedNotes = await renderArchitectureArtifacts(docs, clean, render);
    expect(changedNotes.pageUrl).not.toBe(changedSource.pageUrl);
    expect([...changedNotes.files.keys()].filter((url) => url.endsWith('.md')))
      .not.toEqual([...changedSource.files.keys()].filter((url) => url.endsWith('.md')));
    await writeFile(join(docs, 'evidence.json'), JSON.stringify([{ ...evidence[0], claim: 'Updated claim.' }]));
    const changedEvidence = await renderArchitectureArtifacts(docs, clean, render);
    expect(changedEvidence.pageUrl).not.toBe(changedNotes.pageUrl);
    expect([...changedEvidence.files.keys()].filter((url) => url.endsWith('.json')))
      .not.toEqual([...changedNotes.files.keys()].filter((url) => url.endsWith('.json')));
  });

  it('pins clean evidence to line-specific revision URLs, but never attributes dirty lines to the base revision', async () => {
    const { docs } = await fixture();
    const cleanResult = await renderArchitectureArtifacts(docs, clean, render);
    const cleanPage = cleanResult.files.get(cleanResult.pageUrl)!.content;
    expect(cleanPage).toContain('https://github.com/scottopell/phoenix-ide/blob/abc123/src/scope.rs#L1');
    expect(cleanPage).toContain('https://github.com/scottopell/phoenix-ide/blob/abc123/src/scope.rs#L2');
    const dirty = await renderArchitectureArtifacts(docs, { revision: 'abc123', dirty: true }, render);
    const dirtyPage = dirty.files.get(dirty.pageUrl)!.content;
    expect(dirtyPage).toContain('working-tree changes');
    expect(dirtyPage).toContain('https://github.com/scottopell/phoenix-ide/blob/abc123/src/scope.rs"');
    expect(dirtyPage).not.toContain('/src/scope.rs#L');
    const unknown = await renderArchitectureArtifacts(docs, { revision: null, dirty: false }, render);
    const unknownPage = unknown.files.get(unknown.pageUrl)!.content;
    expect(unknownPage).toContain('No source revision is available');
    expect(unknownPage).not.toContain('github.com/scottopell/phoenix-ide/blob/');
  });

  it('fails when an evidence source file or anchor disappears', async () => {
    const { docs, root } = await fixture();
    await rm(join(root, 'src', 'scope.rs'));
    await expect(renderArchitectureArtifacts(docs, clean, render)).rejects.toThrow(/scope\.rs|ENOENT/);
    await writeFile(join(root, 'src', 'scope.rs'), 'struct OtherRecord;\nfn scope_is_owned() {}\n');
    await expect(renderArchitectureArtifacts(docs, clean, render)).rejects.toThrow(/Missing evidence anchor: src\/scope\.rs :: ScopeRecord/);
  });

  it('fails when a rendered diagram links to an unknown evidence ID', async () => {
    const { docs } = await fixture();
    await expect(renderArchitectureArtifacts(docs, clean, async () => '<svg><a href="#evidence-not-present" /></svg>'))
      .rejects.toThrow(/Broken diagram evidence reference: #evidence-not-present/);
  });

  it('retries a failed plugin generation rather than caching its rejected promise', async () => {
    const { root } = await fixture();
    let fail = true;
    const plugin = architectureDocsPlugin(async () => { if (fail) throw new Error('renderer unavailable'); return svg; });
    (plugin.configResolved as (config: ResolvedConfig) => void)({ root: join(root, 'ui'), define: {} } as ResolvedConfig);
    const load = plugin.load as (id: string) => Promise<string | null>;
    await expect(load('\0virtual:architecture-doc-url')).rejects.toThrow('renderer unavailable');
    fail = false;
    const loaded = await load('\0virtual:architecture-doc-url');
    expect(loaded).toMatch(/^export default "\/assets\/architecture-.*\.html";$/);
  });

  it('recovers from invalid source after HMR and serves dev assets without caching', async () => {
    const { root, docs } = await fixture();
    const plugin = architectureDocsPlugin(render);
    const server = await createServer({ configFile: false, root: join(root, 'ui'), plugins: [plugin],
      server: { middlewareMode: true, hmr: false }, logLevel: 'silent', optimizeDeps: { noDiscovery: true },
      define: { __PHOENIX_UI_SOURCE__: JSON.stringify('abc123'), __PHOENIX_UI_SOURCE_DIRTY__: 'false' } });
    const load = plugin.load as (id: string) => Promise<string | null>;
    const hotUpdate = plugin.handleHotUpdate as (context: HmrContext) => Promise<unknown>;
    const id = '\0virtual:architecture-doc-url';
    const source = join(docs, 'evidence.json');
    const notifyChange = () => hotUpdate({ file: source, server, modules: [] } as unknown as HmrContext);
    try {
      const before = await load(id);
      expect(before).toContain('/assets/architecture-');
      await writeFile(source, '{invalid json');
      await expect(notifyChange()).resolves.toEqual([]);
      await expect(load(id)).rejects.toThrow();
      await writeFile(source, JSON.stringify([{ ...evidence[0], claim: 'Recovered.' }]));
      await expect(notifyChange()).resolves.toEqual([]);
      const after = await load(id);
      expect(after).not.toBe(before);
      const pageUrl = JSON.parse(after!.slice('export default '.length, -1)) as string;
      const httpServer = createHttpServer(server.middlewares);
      try {
        httpServer.listen(0, '127.0.0.1');
        await once(httpServer, 'listening');
        const port = (httpServer.address() as AddressInfo).port;
        const response = await new Promise<{ status: number | undefined; cacheControl: string | undefined; body: string }>((resolve, reject) => {
          get(`http://127.0.0.1:${port}${pageUrl}`, (res) => {
            const chunks: Buffer[] = [];
            res.on('data', (chunk: Buffer) => chunks.push(chunk));
            res.on('end', () => resolve({ status: res.statusCode, cacheControl: res.headers['cache-control'], body: Buffer.concat(chunks).toString() }));
            res.on('error', reject);
          }).on('error', reject);
        });
        expect(response.status).toBe(200);
        expect(response.cacheControl).toBe('no-store');
        expect(response.body).toContain('Recovered.');
        expect(response.body).toContain('working-tree changes');
      } finally { httpServer.close(); await once(httpServer, 'close'); }
    } finally { await server.close(); }
  });

  it('fails on invalid D2 using the real renderer instead of a test override', () => {
    // Invoke the production subprocess directly: Vitest rewrites import.meta.url in renderD2.
    const invoke = () => execFileSync(process.execPath, [join(process.cwd(), 'scripts', 'renderD2.mjs')], {
      input: 'scope: {\n', encoding: 'utf8', timeout: 30_000, maxBuffer: 8 * 1024 * 1024,
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    let failure: { status?: number; stderr?: string } | undefined;
    try { invoke(); } catch (error) { failure = error as typeof failure; }
    expect(failure?.status).toBe(1);
    expect(failure?.stderr).toMatch(/maps must be terminated with \}/);
  }, 40_000);
});
