import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { IconButton } from './IconButton';

describe('IconButton', () => {
  it('shows its label on hover and on keyboard focus', async () => {
    const user = userEvent.setup();
    render(<IconButton icon={<svg />} tooltip="Refresh" />);

    await user.hover(screen.getByRole('button', { name: 'Refresh' }));
    expect(screen.getByRole('tooltip')).toHaveTextContent('Refresh');
    await user.unhover(screen.getByRole('button'));
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();

    await user.tab();
    expect(screen.getByRole('tooltip')).toBeInTheDocument();
    await user.tab();
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
  });

  it('shows no label while disabled', async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<IconButton icon={<svg />} tooltip="Refresh" disabled />);
    await user.hover(screen.getByRole('button', { name: 'Refresh' }));
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
  });
});
