/**
 * FileBrowserOverlay — Mobile modal overlay hosting FileTree
 * REQ-FE-010
 */

import { X } from 'lucide-react';
import { useLayoutEffect, useRef } from 'react';
import { FileTree } from './FileTree';
import { ProjectFiles } from './ProjectFiles';
import './FileBrowserOverlay.css';
import { ORDINARY_GROUNDING, type GroundingContext } from './groundingContext';

interface Props {
  grounding?: GroundingContext;
  isOpen: boolean;
  rootPath: string;
  conversationId: string;
  onClose: () => void;
  onFileSelect: (filePath: string, rootDir: string) => void;
}

export function FileBrowserOverlay({ isOpen, rootPath, conversationId, onClose, onFileSelect, grounding = ORDINARY_GROUNDING }: Props) {
  const projectMember = grounding.kind === 'project_member' ? grounding.memberId : null;
  const dialogRef = useRef<HTMLDialogElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    dialog.showModal();
    closeRef.current?.focus({ preventScroll: true });
    return () => { dialog.close(); };
  }, [isOpen, projectMember]);
  if (!isOpen || grounding.kind === 'project_unavailable') return null;
  const displayPath = rootPath.length > 40
    ? '.../' + rootPath.split('/').slice(-2).join('/')
    : rootPath;

  const overlay = (
    <div className="file-browser-overlay" onClick={onClose}>
      <div className="file-browser-container" onClick={e => e.stopPropagation()}>
        <div className="file-browser-header">
          <div className="file-browser-heading">
            <div className="file-browser-path" title={projectMember ? undefined : rootPath}>{projectMember ? 'Project files · read-only' : displayPath}</div>
            {grounding.kind === 'coordinator_home' && (
              <div>Coordinator home · Scope: {grounding.workScopeId ?? 'unavailable'}</div>
            )}
          </div>
          <button type="button" ref={closeRef} className="file-browser-btn" onClick={onClose} aria-label="Close">
            <X size={20} />
          </button>
        </div>
        <div className="file-browser-content">
          {projectMember ? <ProjectFiles key={projectMember} memberId={projectMember} /> : <FileTree
            key={`${conversationId}\0${rootPath}`}
            rootPath={rootPath}
            onFileSelect={onFileSelect}
            conversationId={conversationId}
          />}
        </div>
      </div>
    </div>
  );
  return projectMember ? (
    <dialog ref={dialogRef} className="project-file-browser-modal" aria-label="Browse Project files"
      onCancel={event => {
        event.preventDefault();
        onClose();
      }}>
      {overlay}
    </dialog>
  ) : overlay;
}
