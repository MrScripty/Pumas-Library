import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { LocalOllamaRemoval } from '@pumas/desktop-contract';
import { ValidationError } from '../errors';
import { LocalOllamaNotice } from './LocalOllamaNotice';
import { LocalOllamaPanel } from './LocalOllamaPanel';
import { testRuntimeProvidersResponse } from '../test/runtimeProviders';

const openInstall = vi.fn();

const { apiMock } = vi.hoisted(() => ({
  apiMock: {
    get_local_ollama_removal: vi.fn(),
    accept_local_ollama_proposal: vi.fn(),
    acknowledge_local_ollama_removal: vi.fn(),
    remove_local_ollama_versions: vi.fn(),
    delete_runtime_profile: vi.fn(),
  },
}));

vi.mock('../api/adapter', () => ({
  api: apiMock,
  getElectronAPI: () => ({ get_runtime_providers: () => Promise.resolve(testRuntimeProvidersResponse()) }),
  isAPIAvailable: () => true,
}));

function removal(overrides: Partial<LocalOllamaRemoval> = {}): LocalOllamaRemoval {
  const proposal = {
    model_id: 'llm/example/qwen',
    model_name: 'Qwen',
    ollama_profile_id: 'ollama-default',
    model_alias: 'qwen:latest',
    state: 'ready',
    reason: null,
    creates_profile: true,
    llama_cpp_profile: {
      profile_id: 'llama-cpp-from-ollama-default',
      provider: 'llama_cpp',
      provider_mode: 'llama_cpp_router',
      management_mode: 'managed',
      name: 'llama.cpp (from Ollama Default)',
      enabled: true,
      device: { mode: 'auto' },
      scheduler: { auto_load: true },
    },
    runnable_engines: ['llama.cpp'],
  } as LocalOllamaRemoval['proposals'][number];
  return {
    was_used: true,
    acknowledged: false,
    reason: 'Pumas no longer runs Ollama on this computer.',
    profiles: [{
      profile_id: 'ollama-default',
      name: 'Ollama Default',
      management_mode: 'managed',
      endpoint_url: 'http://127.0.0.1:11434',
    }],
    proposals: [
      proposal,
      {
        ...proposal,
        model_id: 'llm/example/odd',
        model_name: 'Odd',
        state: 'unavailable',
        reason: 'selected provider does not support this format',
        creates_profile: false,
        llama_cpp_profile: null,
        runnable_engines: ['Torch'],
      },
    ],
    installed_versions: { path: '/pumas/ollama-versions', bytes: 4 * 1024 ** 3, versions: ['v0.13.0'] },
    model_store: { path: '/home/me/.ollama/models', bytes: 9 * 1024 ** 3, versions: [] },
    processes: [],
    ...overrides,
  };
}

function reply(value: LocalOllamaRemoval) {
  apiMock.get_local_ollama_removal.mockResolvedValue({ success: true, removal: value });
}

beforeEach(() => {
  vi.resetAllMocks();
  reply(removal());
  apiMock.acknowledge_local_ollama_removal.mockResolvedValue({ success: true });
});

describe('LocalOllamaNotice', () => {
  it('says once that Pumas no longer runs Ollama and saves that it was read', async () => {
    render(<LocalOllamaNotice onShowDetails={vi.fn()} />);
    expect(await screen.findByRole('status')).toHaveTextContent('Pumas no longer runs Ollama on this computer.');
    fireEvent.click(screen.getByRole('button', { name: 'Got it' }));
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
    expect(apiMock.acknowledge_local_ollama_removal).toHaveBeenCalledTimes(1);
  });

  it('opens the details and counts that as read', async () => {
    const onShowDetails = vi.fn();
    render(<LocalOllamaNotice onShowDetails={onShowDetails} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Show details' }));
    expect(onShowDetails).toHaveBeenCalledTimes(1);
    expect(apiMock.acknowledge_local_ollama_removal).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['never used Ollama', { was_used: false }],
    ['already read it', { acknowledged: true }],
  ])('stays quiet for a person who %s', async (_case, overrides) => {
    reply(removal(overrides));
    const { container } = render(<LocalOllamaNotice onShowDetails={vi.fn()} />);
    await waitFor(() => expect(apiMock.get_local_ollama_removal).toHaveBeenCalled());
    expect(container).toBeEmptyDOMElement();
  });
});

describe('LocalOllamaPanel', () => {
  it('shows each model with its llama.cpp proposal or the reason there is none', async () => {
    render(<LocalOllamaPanel isShown onOpenRuntimeInstall={openInstall} />);
    const models = await screen.findByRole('list', { name: 'Models that ran on Ollama' });
    expect(models).toHaveTextContent('llama.cpp with a new preset, llama.cpp (from Ollama Default). Clients call it qwen:latest.');
    expect(models).toHaveTextContent('Selected provider does not support this format. Engines that can run it: Torch.');
    expect(within(models).getAllByRole('button')).toHaveLength(1);
  });

  it('moves a model only when asked, and shows why the backend refused', async () => {
    apiMock.accept_local_ollama_proposal.mockResolvedValueOnce({ success: false, error: 'The preset changed.' });
    render(<LocalOllamaPanel isShown onOpenRuntimeInstall={openInstall} />);
    const move = await screen.findByRole('button', { name: 'Use llama.cpp for Qwen' });
    expect(apiMock.accept_local_ollama_proposal).not.toHaveBeenCalled();
    fireEvent.click(move);
    expect(await screen.findByRole('alert')).toHaveTextContent('The preset changed.');

    apiMock.accept_local_ollama_proposal.mockResolvedValueOnce({ success: true });
    await waitFor(() => expect(move).toBeEnabled());
    fireEvent.click(move);
    expect(await screen.findByText('Qwen is set up for llama.cpp as qwen:latest.')).toBeInTheDocument();
    expect(apiMock.accept_local_ollama_proposal).toHaveBeenLastCalledWith('llm/example/qwen');
  });

  it('says where the files are and removes only the versions Pumas installed, after asking', async () => {
    apiMock.remove_local_ollama_versions.mockResolvedValue({ success: true, freed_bytes: 4 * 1024 ** 3 });
    render(<LocalOllamaPanel isShown onOpenRuntimeInstall={openInstall} />);
    expect(await screen.findByText(/v0\.13\.0 in \/pumas\/ollama-versions/)).toBeInTheDocument();
    expect(screen.getByText(/In \/home\/me\/\.ollama\/models\./)).toHaveTextContent('Pumas never changes or removes them');

    fireEvent.click(screen.getByRole('button', { name: 'Remove these versions' }));
    expect(apiMock.remove_local_ollama_versions).not.toHaveBeenCalled();
    // Nothing is left to list after this, but the result still shows.
    reply(removal({ was_used: false, proposals: [], profiles: [], installed_versions: null }));
    fireEvent.click(await screen.findByRole('button', { name: 'Remove' }));
    await waitFor(() => expect(apiMock.remove_local_ollama_versions).toHaveBeenCalledTimes(1));
    expect(await screen.findByText(/Removed the Ollama versions Pumas installed/)).toBeInTheDocument();
  });

  it('says which proposals go before deleting an old preset', async () => {
    apiMock.delete_runtime_profile.mockResolvedValue({ success: true });
    render(<LocalOllamaPanel isShown onOpenRuntimeInstall={openInstall} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Delete the old preset Ollama Default' }));
    expect(await screen.findByText(/lose their llama\.cpp proposal: Qwen\./)).toBeInTheDocument();
    expect(apiMock.delete_runtime_profile).not.toHaveBeenCalled();
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Delete' }));
    await waitFor(() => expect(apiMock.delete_runtime_profile).toHaveBeenCalledWith('ollama-default'));
  });

  it('deletes a preset no proposal needs without asking', async () => {
    reply(removal({ proposals: [] }));
    apiMock.delete_runtime_profile.mockResolvedValue({ success: true });
    render(<LocalOllamaPanel isShown onOpenRuntimeInstall={openInstall} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Delete the old preset Ollama Default' }));
    await waitFor(() => expect(apiMock.delete_runtime_profile).toHaveBeenCalledWith('ollama-default'));
  });

  it('offers to install llama.cpp before and after a model is moved to it', async () => {
    const [ready] = removal().proposals;
    if (!ready) throw new ValidationError('the fixture has no proposal', 'proposals');
    const reason = 'llama.cpp is not installed. Install it to run this model.';
    reply(removal({ proposals: [{ ...ready, state: 'needs_llama_cpp', reason }] }));
    apiMock.accept_local_ollama_proposal.mockResolvedValue({ success: true });
    render(<LocalOllamaPanel isShown onOpenRuntimeInstall={openInstall} />);
    expect(await screen.findByRole('button', { name: 'Install llama.cpp' })).toBeInTheDocument();

    reply(removal({ proposals: [] }));
    fireEvent.click(screen.getByRole('button', { name: 'Use llama.cpp for Qwen' }));
    expect(await screen.findByText(`Qwen is set up for llama.cpp as qwen:latest. ${reason}`)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Install llama.cpp' }));
    expect(openInstall).toHaveBeenCalledWith('llama-cpp');
  });

  it('reads afresh each time the page is shown', async () => {
    const { rerender } = render(<LocalOllamaPanel isShown={false} />);
    expect(apiMock.get_local_ollama_removal).not.toHaveBeenCalled();
    rerender(<LocalOllamaPanel isShown />);
    expect(await screen.findByRole('button', { name: 'Use llama.cpp for Qwen' })).toBeInTheDocument();
    rerender(<LocalOllamaPanel isShown={false} />);
    reply(removal({ proposals: [] }));
    rerender(<LocalOllamaPanel isShown />);
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Use llama.cpp for Qwen' })).not.toBeInTheDocument());
  });

  it('shows why the details could not be read and tries again', async () => {
    apiMock.get_local_ollama_removal.mockRejectedValue(new Error('backend unavailable'));
    render(<LocalOllamaPanel isShown onOpenRuntimeInstall={openInstall} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('backend unavailable');
    reply(removal());
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByRole('button', { name: 'Use llama.cpp for Qwen' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});
