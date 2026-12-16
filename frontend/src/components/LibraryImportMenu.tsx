/** One Import control for the library: model files from this computer, or a source in S3. */

import { useState } from 'react';
import { ChevronDown, Database, FolderOpen, Import } from 'lucide-react';
import { Popover } from './ui';

interface LibraryImportMenuProps {
  onImportFiles: () => void;
  onImportFromS3: () => void;
  /** The file chooser is open, so another one cannot start. */
  isChoosingFiles: boolean;
}

export function LibraryImportMenu({ onImportFiles, onImportFromS3, isChoosingFiles }: LibraryImportMenuProps) {
  const [isOpen, setIsOpen] = useState(false);
  const choose = (action: () => void) => {
    setIsOpen(false);
    action();
  };

  return (
    <Popover
      isOpen={isOpen}
      onOpenChange={setIsOpen}
      label="Import models"
      rootClassName="menu-anchor"
      contentClassName="menu"
      trigger={(triggerProps) => (
        <button {...triggerProps} type="button" className="btn" aria-label="Import models">
          <Import className="i sm" aria-hidden="true" />
          Import
          <ChevronDown className="i xs" aria-hidden="true" />
        </button>
      )}
    >
      <button
        type="button"
        className="menu-item"
        onClick={() => choose(onImportFiles)}
        disabled={isChoosingFiles}
      >
        <FolderOpen className="i sm" aria-hidden="true" />
        <span className="t">From files…</span>
      </button>
      <button type="button" className="menu-item" onClick={() => choose(onImportFromS3)}>
        <Database className="i sm" aria-hidden="true" />
        <span className="t">From S3…</span>
      </button>
    </Popover>
  );
}
