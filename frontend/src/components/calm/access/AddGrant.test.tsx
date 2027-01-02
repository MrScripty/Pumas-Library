import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import type { RemoteProviderView } from '@pumas/desktop-contract';
import { AddGrant } from './AddGrant';

const openai = { id: 'openai', display_name: 'OpenAI', price_source: 'price_list' } as unknown as RemoteProviderView;

it('allows no cloud models once the last provider is off', async () => {
  const user = userEvent.setup();
  const form = (cloud: RemoteProviderView[]) => (
    <AddGrant
      name="Laptop"
      operations={['chat']}
      grants={[]}
      libraryModels={[]}
      cloud={cloud}
      onlyCloud={false}
      busy={false}
      budgetOpen={false}
      onPickCloud={vi.fn()}
      onAdd={vi.fn()}
      onCancel={vi.fn()}
    />
  );
  const { rerender } = render(form([openai]));
  await user.selectOptions(screen.getByLabelText('Model'), 'All cloud models');
  expect(screen.getByRole('button', { name: 'Allow' })).toBeEnabled();
  rerender(form([]));
  expect(screen.getByLabelText('Model')).toHaveValue('');
  expect(screen.getByRole('button', { name: 'Allow' })).toBeDisabled();
});
