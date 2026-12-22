import type { ReactNode } from 'react';

interface NotInstalledProps {
  glyph: ReactNode;
  name: string;
  description: string;
  /** What installs it: a version choice, an Install button or its progress. */
  children?: ReactNode;
}

/** A plugin that is not installed yet: its mark, one line about it, and how to install it. */
export function NotInstalled({ glyph, name, description, children }: NotInstalledProps) {
  return (
    <div className="empty">
      {glyph}
      <h1>{name} is not installed</h1>
      <p>{description}</p>
      {children}
    </div>
  );
}
