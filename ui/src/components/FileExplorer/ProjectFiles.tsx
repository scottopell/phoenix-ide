import { createContext, useContext, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import './ProjectFiles.css';

type Root = { ordinal: number; label: string };
type Entry = { name: string; directory: boolean };
type Contents =
  | { kind: 'roots'; roots: Root[] }
  | { kind: 'directory'; entries: Entry[] }
  | { kind: 'text'; text: string };
type RequestState = { kind: 'loading' } | { kind: 'error'; message: string } | Contents;

const unavailable = 'Project files unavailable. Check that this member is live and you’re browsing from the Phoenix host.';
const ProjectFileDenial = createContext<() => void>(() => {});

function useProjectContents(memberId: string, query: string) {
  const [result, setResult] = useState<RequestState>({ kind: 'loading' });
  const deny = useContext(ProjectFileDenial);
  useEffect(() => {
    const request = new AbortController();
    fetch(`/api/managed-projects/members/${encodeURIComponent(memberId)}/files${query}`, {
      signal: request.signal,
      cache: 'no-store',
    }).then(async response => {
      if (!response.ok) {
        // Not-found deliberately also represents authority loss. Never retain
        // previously authorized data when we cannot distinguish the two.
        if ([401, 403, 404].includes(response.status)) {
          if (!request.signal.aborted) deny();
          return;
        }
        const message = response.status === 415 ? 'Only small UTF-8 text files can be opened.'
          : response.status === 413 ? 'This folder has too many entries to display.'
          : unavailable;
        throw new Error(message);
      }
      return await response.json() as Contents;
    }).then(contents => {
      if (contents && !request.signal.aborted) setResult(contents);
    }).catch(error => {
      if (!request.signal.aborted) setResult({ kind: 'error', message: error instanceof Error ? error.message : 'Project files unavailable.' });
    });
    return () => request.abort();
  }, [memberId, query, deny]);
  return result;
}

function selection(root: number, path: string) {
  return new URLSearchParams({ root: String(root), path });
}

function Directory({ memberId, root, path, label, onFile }: {
  memberId: string; root: number; path: string; label: string;
  onFile: (root: number, path: string, trigger: HTMLButtonElement) => void;
}) {
  const [open, setOpen] = useState(false);
  return <details onToggle={event => setOpen(event.currentTarget.open)}>
    <summary>{label}</summary>
    {open && <Entries memberId={memberId} root={root} path={path} onFile={onFile} />}
  </details>;
}

function Entries({ memberId, root, path, onFile }: {
  memberId: string; root: number; path: string; onFile: (root: number, path: string, trigger: HTMLButtonElement) => void;
}) {
  const result = useProjectContents(memberId, `?${selection(root, path)}`);
  if (result.kind !== 'directory') return <Status result={result} />;
  if (!result.entries.length) return <p>Empty folder</p>;
  return <ul>{result.entries.map(entry => {
    const child = path ? `${path}/${entry.name}` : entry.name;
    return <li key={entry.name}>{entry.directory
      ? <Directory memberId={memberId} root={root} path={child} label={entry.name} onFile={onFile} />
      : <button type="button" onClick={event => onFile(root, child, event.currentTarget)}>{entry.name}</button>}
    </li>;
  })}</ul>;
}

function Status({ result }: { result: RequestState }) {
  return <p role="status">{result.kind === 'loading' ? 'Loading…'
    : result.kind === 'error' ? result.message : 'Project files unavailable.'}</p>;
}

function TextFile({ memberId, root, path, onBack }: {
  memberId: string; root: number; path: string; onBack: () => void;
}) {
  const backRef = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => { backRef.current?.focus(); }, []);
  const query = selection(root, path);
  query.set('text', 'true');
  const result = useProjectContents(memberId, `?${query}`);
  return <div>
    <button type="button" ref={backRef} onClick={onBack}>Back to Project files</button>
    <p>{path}</p>
    {result.kind === 'text' ? <pre>{result.text}</pre> : <Status result={result} />}
  </div>;
}

export function ProjectFiles({ memberId }: { memberId: string }) {
  return <ProjectFileSession key={memberId} memberId={memberId} />;
}

function ProjectFileSession({ memberId }: { memberId: string }) {
  const [denied, deny] = useState(false);
  const sectionRef = useRef<HTMLElement>(null);
  const restoreOnDenial = useRef(false);
  const invalidate = useCallback(() => {
    restoreOnDenial.current = sectionRef.current?.contains(document.activeElement) ?? false;
    deny(true);
  }, []);
  useLayoutEffect(() => {
    if (denied && restoreOnDenial.current && document.activeElement === document.body) {
      sectionRef.current?.focus();
    }
  }, [denied]);
  return <section ref={sectionRef} tabIndex={-1} className="project-files" aria-label="Project files">
    {denied ? <p role="status">{unavailable}</p> :
      <ProjectFileDenial.Provider value={invalidate}>
        <ProjectFileTree memberId={memberId} />
      </ProjectFileDenial.Provider>}
  </section>;
}

function ProjectFileTree({ memberId }: { memberId: string }) {
  const result = useProjectContents(memberId, '');
  const [file, setFile] = useState<{ root: number; path: string } | null>(null);
  const origin = useRef<HTMLButtonElement | null>(null);
  const tree = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (file || !origin.current) return;
    const trigger = origin.current;
    origin.current = null;
    if (document.activeElement === document.body) {
      (trigger.isConnected ? trigger : tree.current?.querySelector('summary'))?.focus();
    }
  }, [file]);
  return <>
    {file && <TextFile key={`${file.root}:${file.path}`} memberId={memberId} {...file} onBack={() => setFile(null)} />}
    <div ref={tree} hidden={file !== null}>
      {result.kind === 'roots' ? result.roots.map(root => <Directory key={root.ordinal} memberId={memberId}
        root={root.ordinal} label={root.label} path="" onFile={(ordinal, path, trigger) => {
          origin.current = trigger;
          setFile({ root: ordinal, path });
        }} />)
        : <Status result={result} />}
    </div>
  </>;
}
