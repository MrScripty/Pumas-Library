import type { ReactNode } from 'react';

interface FactProps {
  icon: ReactNode;
  label: string;
  children: ReactNode;
  testId?: string | undefined;
}

/** One cell of a plugin page's facts strip (`<dl className="facts">`). */
export function Fact({ icon, label, children, testId }: FactProps) {
  return (
    <div className="fact">
      <dt>
        {icon}
        {label}
      </dt>
      <dd data-testid={testId}>{children}</dd>
    </div>
  );
}
