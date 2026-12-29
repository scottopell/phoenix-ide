import React from 'react';
import { resolveFilePathCopyValues } from './filePathCopy';
import type { FilePathCopyContext } from './linkify';

export interface FilePathLinkProps {
  filePath: string;
  line?: number | undefined;
  endLine?: number | undefined;
  onFileClick?: ((filePath: string, line?: number, endLine?: number) => void) | undefined;
  filePathCopyContext?: FilePathCopyContext | undefined;
  children?: React.ReactNode;
}

export function FilePathLink({ filePath, line, endLine, onFileClick, filePathCopyContext, children }: FilePathLinkProps) {
  if (!onFileClick) {
    return (
      <span className="file-path-text" title="File viewer unavailable in this view">
        {children ?? filePath}
      </span>
    );
  }
  const copyValues = filePathCopyContext
    ? resolveFilePathCopyValues(filePath, filePathCopyContext.rootDir)
    : undefined;
  const activate = () => {
    if (line !== undefined) {
      onFileClick(filePath, line, endLine);
    } else {
      onFileClick(filePath);
    }
  };
  const lineSuffix = line !== undefined
    ? (endLine !== undefined && endLine > line ? `:${line}-${endLine}` : `:${line}`)
    : '';
  return (
    <span
      role="button"
      tabIndex={0}
      onClick={activate}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          activate();
        }
      }}
      className="file-path-link"
      title={`Open ${filePath}${lineSuffix}`}
      data-file-path={filePath}
      {...(line !== undefined ? { 'data-file-line': String(line) } : {})}
      {...(endLine !== undefined ? { 'data-file-end-line': String(endLine) } : {})}
      {...(copyValues
        ? {
            'data-file-absolute-path': copyValues.absolutePath,
            'data-file-relative-path': copyValues.relativePath,
          }
        : {})}
    >
      {children ?? filePath}
    </span>
  );
}