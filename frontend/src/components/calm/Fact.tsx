import type { ReactNode } from 'react';

interface FactProps {
  icon: ReactNode;
  label: string;
  children: ReactNode;
  /** Detail shown on hover, such as a full value the cell shortens. */
  title?: string | undefined;
  testId?: string | undefined;
}

/** One cell of a plugin page's facts strip (`<dl className="facts">`). */
export function Fact({ icon, label, children, title, testId }: FactProps) {
  return (
    <div className="fact" title={title}>
      <dt>
        {icon}
        {label}
      </dt>
      <dd data-testid={testId}>{children}</dd>
    </div>
  );
}
