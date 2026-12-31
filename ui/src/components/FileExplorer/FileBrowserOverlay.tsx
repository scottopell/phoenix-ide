/**
 * FileBrowserOverlay — Mobile modal overlay hosting FileTree
 * REQ-FE-010
 */

import { X } from 'lucide-react';
import { FileTree } from './FileTree';
import { useViewerSlotCommands } from '../../contexts/ViewerSlotContext';
import './FileBrowserOverlay.css';
import { ORDINARY_GROUNDING, type GroundingContext } from './groundingContext';

interface Props {
  grounding?: GroundingContext;
  isOpen: boolean;
  rootPath: string;
  conversationId: string;
  onClose: () => void;
  onFileSelect: (filePath: string, rootDir: string) => void;
  canOpenWorkspaceDiff?: boolean | undefined;
}

export function FileBrowserOverlay({ isOpen, rootPath, conversationId, onClose, onFileSelect, canOpenWorkspaceDiff = false, grounding = ORDINARY_GROUNDING }: Props) {
  const { openDiffFullscreen } = useViewerSlotCommands();
  if (!isOpen) return null;

  const displayPath = rootPath.length > 40
    ? '.../' + rootPath.split('/').slice(-2).join('/')
    : rootPath;

  return (
    <div className="file-browser-overlay" onClick={onClose}>
      <div className="file-browser-container" onClick={e => e.stopPropagation()}>
        <div className="file-browser-header">
          <div className="file-browser-heading">
            <div className="file-browser-path" title={rootPath}>{displayPath}</div>
            {grounding.kind === 'coordinator_home' ? (
              <div>Coordinator home · Scope: {grounding.workScopeId ?? 'unavailable'}</div>
            ) : canOpenWorkspaceDiff && (
              <button
                type="button"
                className="file-browser-open-diff"
                onClick={() => {
                  onClose();
                  openDiffFullscreen('workspace');
                }}
              >
                Open Workspace Diff
              </button>
            )}
          </div>
          <button className="file-browser-btn" onClick={onClose} aria-label="Close">
            <X size={20} />
          </button>
        </div>
        <div className="file-browser-content">
          <FileTree
            key={`${conversationId}\0${rootPath}`}
            rootPath={rootPath}
            onFileSelect={onFileSelect}
            conversationId={conversationId}
          />
        </div>
      </div>
    </div>
  );
}
