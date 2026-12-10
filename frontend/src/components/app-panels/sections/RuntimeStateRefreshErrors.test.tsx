import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { OllamaModelSection } from './OllamaModelSection';

const { apiMock, isApiAvailableMock } = vi.hoisted(() => ({
  apiMock: {
    ollama_list_models: vi.fn(),
    ollama_list_running: vi.fn(),
  },
  isApiAvailableMock: vi.fn<() => boolean>(),
}));

vi.mock('../../../api/adapter', () => ({
  api: apiMock,
  getElectronAPI: () => undefined,
  isAPIAvailable: isApiAvailableMock,
}));

describe('runtime state refresh failures', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    isApiAvailableMock.mockReturnValue(true);
    apiMock.ollama_list_models.mockResolvedValue({ success: true, models: [] });
    apiMock.ollama_list_running.mockResolvedValue({ success: true, models: [] });
  });

  it('shows a thrown Ollama refresh failure instead of an empty model list', async () => {
    apiMock.ollama_list_models.mockRejectedValueOnce(new Error('connection refused'));
    render(<OllamaModelSection connectionUrl="http://127.0.0.1:11434" isRunning={true} modelGroups={[]} />);

    expect(await screen.findByRole('alert')).toHaveTextContent('Could not refresh Ollama state: connection refused');
  });

  it('shows a refused running-model refresh with the backend reason', async () => {
    // The backend refuses with an RPC error; its reply has no failure shape.
    apiMock.ollama_list_running.mockRejectedValueOnce(new Error('ps endpoint timed out'));
    render(<OllamaModelSection connectionUrl="http://127.0.0.1:11434" isRunning={true} modelGroups={[]} />);

    expect(await screen.findByRole('alert'))
      .toHaveTextContent('Could not refresh Ollama state: ps endpoint timed out');
  });
});
