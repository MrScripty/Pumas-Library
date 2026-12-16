/**
 * Library-only variant: runs under vitest.library-only.config.ts, which
 * compiles __FEATURE_INFERENCE_PLUGINS__ out and resolves the same build-time
 * aliases as `vite build --mode library-only`.
 */
import { render, screen, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';

vi.mock('../api/adapter', () => ({
  api: {},
  getElectronAPI: () => null,
  isAPIAvailable: () => false,
}));

import App from '@app-entry';
import { ModelRuntimeRouteEditor } from '@runtime-route-editor';
import { LauncherRootRecoveryProvider } from '../hooks/useLauncherRootRecovery';
import { LocalModelsList } from '../components/LocalModelsList';
import { ModelMetadataModalTabs } from '../components/ModelMetadataModalTabs';

describe('library-only renderer variant', () => {
  it('is compiled with inference plugins disabled', () => {
    expect(__FEATURE_INFERENCE_PLUGINS__).toBe(false);
  });

  it('mounts the library without engines in the rail', () => {
    render(<LauncherRootRecoveryProvider><App /></LauncherRootRecoveryProvider>);

    const places = screen.getByRole('navigation', { name: 'Places' });
    expect(within(places).getAllByRole('button').map((button) => button.getAttribute('aria-label'))).toEqual([
      'Library',
      'Find models',
    ]);
    const alerts = screen.getAllByRole('alert').map((alert) => alert.textContent);
    expect(alerts).toContain('Library unavailable. The desktop backend is not available.');
    expect(alerts).toContain('Download list unavailable: The desktop backend is not available.');
  });

  it('opens Library maintenance from the header and keeps Library current in the rail', async () => {
    render(<LauncherRootRecoveryProvider><App /></LauncherRootRecoveryProvider>);

    await userEvent.click(screen.getByRole('button', { name: 'Library maintenance' }));
    expect(screen.getByRole('heading', { name: 'Library maintenance', level: 1 })).toHaveFocus();
    const places = screen.getByRole('navigation', { name: 'Places' });
    expect(within(places).getByRole('button', { name: 'Library' })).toHaveAttribute('aria-current', 'page');
  });

  it('offers no run control and an empty runtime route editor', () => {
    const model = { id: 'llm/example', name: 'Example', category: 'llm' };
    render(
      <LocalModelsList
        modelGroups={[{ category: 'llm', models: [model] }]}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId={null}
        totalModels={1}
        hasFilters={false}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
      />
    );
    expect(screen.getByText('Example')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /^Run / })).not.toBeInTheDocument();

    const { container: routeContainer } = render(
      <ModelRuntimeRouteEditor {...({} as Parameters<typeof ModelRuntimeRouteEditor>[0])} />
    );
    expect(routeContainer).toBeEmptyDOMElement();
  });

  it('omits the serving tab from model metadata', () => {
    render(
      <ModelMetadataModalTabs
        activeSource="stored"
        embeddedFileType={null}
        embeddedMetadata={null}
        storedMetadata={{}}
        onActiveSourceChange={vi.fn()}
      />
    );

    expect(screen.getByRole('button', { name: /Stored/ })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Serving/ })).not.toBeInTheDocument();
  });
});
