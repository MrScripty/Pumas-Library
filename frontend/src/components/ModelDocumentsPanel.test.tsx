import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import '../test/documentWorker';
import { ModelDocumentsPanel } from './ModelDocumentsPanel';

const { getModelDocumentsMock, backfillMock } = vi.hoisted(() => ({
  getModelDocumentsMock: vi.fn(),
  backfillMock: vi.fn(),
}));

vi.mock('../api/models', () => ({
  modelsAPI: {
    getModelDocuments: getModelDocumentsMock,
    backfillModelCompanionFiles: backfillMock,
  },
}));

const stored = {
  model_id: 'llm/acme/model',
  model_card: {
    path: 'README.md',
    size_bytes: 40,
    content: '---\nlicense: apache-2.0\n---\n# Acme model card\n',
    format: 'markdown',
    body: '# Acme model card\n\n![Logo](logo.png) ![Plot](https://example.com/plot.png)\n',
    front_matter: {
      license: 'apache-2.0', base_model: ['acme/base'], tags: ['a', 'b'], 'model-index': [{ name: 'x' }], extra: 7,
    },
    assets: [
      {
        id: '0123456789abcdef0123456789abcdef', reference: 'logo.png', used_as: 'image', kind: 'stored',
        path: 'logo.png', size_bytes: 9, media_type: 'image/png',
      },
      {
        id: 'fedcba9876543210fedcba9876543210', reference: 'https://example.com/plot.png', used_as: 'image',
        kind: 'remote', missing: { code: 'not_stored', message: 'This file is not saved with the model' },
      },
    ],
  },
  licenses: [
    { path: 'LICENSE', size_bytes: 18, content: 'Apache License 2.0 *as written*', format: 'text' },
    { path: 'NOTICE.md', size_bytes: 18, content: '# Notice', format: 'markdown', body: '# Notice' },
  ],
  code_files: [{ path: 'modeling_acme.py', size_bytes: 22 }],
  requires_custom_code: true,
  custom_code_sources: ['modeling_acme.py'],
  backfill_available: true,
};

describe('ModelDocumentsPanel', () => {
  beforeEach(() => vi.resetAllMocks());

  it('renders the backend card, license and code', async () => {
    getModelDocumentsMock.mockResolvedValue(stored);
    render(<ModelDocumentsPanel modelId="llm/acme/model" />);
    expect(await screen.findByText('Acme model card')).toBeTruthy();
    expect(screen.queryByText(/license: apache-2.0/)).toBeNull();
    expect(screen.getByAltText('Logo')).toHaveAttribute(
      'src', 'pumas-card-asset://asset/llm%2Facme%2Fmodel/0123456789abcdef0123456789abcdef',
    );
    expect(screen.getByText('This file is not saved with the model')).toBeInTheDocument();
    // A plain license is shown as written; a Markdown one is rendered.
    expect(screen.getByText('Apache License 2.0 *as written*').tagName).toBe('PRE');
    // Only an opened license is formatted.
    expect(screen.queryByRole('heading', { name: 'Notice', hidden: true })).toBeNull();
    const notice = screen.getByText('NOTICE.md').parentElement as HTMLDetailsElement;
    notice.open = true;
    fireEvent(notice, new Event('toggle'));
    expect(screen.getByRole('heading', { name: 'Notice' })).toBeInTheDocument();
    expect(screen.getByText(/modeling_acme\.py/)).toBeTruthy();
    expect(screen.getByText(/never executes/)).toBeTruthy();
  });

  it('shows front matter as facts, with the rest behind a click', async () => {
    getModelDocumentsMock.mockResolvedValue(stored);
    render(<ModelDocumentsPanel modelId="llm/acme/model" />);
    const licenseFact = (await screen.findAllByText('License')).find((element) => element.tagName === 'DT');
    expect(licenseFact?.nextElementSibling).toHaveTextContent('apache-2.0');
    expect(screen.getByRole('link', { name: 'acme/base' })).toHaveAttribute('href', 'https://huggingface.co/acme/base');
    expect(screen.getByText('Tags').nextElementSibling).toHaveTextContent('a, b');
    expect(screen.getByText('2 more fields from the card').closest('details')).not.toHaveAttribute('open');
  });

  it('says why front matter could not be read and still shows the card', async () => {
    getModelDocumentsMock.mockResolvedValue({
      ...stored,
      model_card: { ...stored.model_card, front_matter: undefined, front_matter_error: 'The front matter is not valid YAML: x' },
    });
    render(<ModelDocumentsPanel modelId="llm/acme/model" />);
    expect(await screen.findByText(/not valid YAML/)).toBeInTheDocument();
    expect(await screen.findByText('Acme model card')).toBeInTheDocument();
  });

  it('shows the front matter of a Markdown license too', async () => {
    getModelDocumentsMock.mockResolvedValue({
      ...stored,
      model_card: undefined,
      licenses: [{
        path: 'LICENSE.md', size_bytes: 40, content: '---\nlicense_name: acme-terms\n---\n# Terms\n', format: 'markdown',
        body: '# Terms\n', front_matter: { license_name: 'acme-terms' },
      }],
    });
    render(<ModelDocumentsPanel modelId="llm/acme/model" />);
    expect(await screen.findByText('acme-terms')).toBeInTheDocument();
    expect(await screen.findByRole('heading', { name: 'Terms' })).toBeInTheDocument();
  });

  it('ignores an answer for a model that is no longer shown', async () => {
    let answerFirst: (value: unknown) => void = () => {};
    getModelDocumentsMock.mockImplementation((id: string) => id === 'first'
      ? new Promise((resolve) => { answerFirst = resolve; })
      : Promise.resolve({ ...stored, model_card: { ...stored.model_card, body: '# Second card' } }));
    const { rerender } = render(<ModelDocumentsPanel modelId="first" />);
    rerender(<ModelDocumentsPanel modelId="second" />);
    expect(await screen.findByText('Second card')).toBeInTheDocument();
    answerFirst({ ...stored, model_card: { ...stored.model_card, body: '# First card' } });
    await Promise.resolve();
    expect(screen.queryByText('First card')).toBeNull();
    expect(screen.getByText('Second card')).toBeInTheDocument();
  });

  it('plans a backfill first and fetches only when asked', async () => {
    getModelDocumentsMock.mockResolvedValue({ ...stored, model_card: undefined, licenses: [] });
    backfillMock.mockResolvedValue({
      dry_run: true,
      generated_at: '',
      file_count: 1,
      total_bytes: 40,
      skipped_models: 0,
      failed_models: 0,
      models: [
        {
          model_id: 'llm/acme/model',
          outcome: 'planned',
          revision: '0123456789abcdef0123456789abcdef01234567',
          files: [{ path: 'README.md', kind: 'model_card', size_bytes: 40 }],
        },
      ],
    });
    render(<ModelDocumentsPanel modelId="llm/acme/model" />);
    fireEvent.click(await screen.findByText('Check for missing card, license, code and card images'));
    expect(await screen.findByText(/Would fetch 1 file/)).toBeTruthy();
    expect(backfillMock).toHaveBeenCalledWith('llm/acme/model', true);
    fireEvent.click(screen.getByText('Fetch them'));
    await screen.findByText(/Would fetch|Fetched/);
    expect(backfillMock).toHaveBeenLastCalledWith('llm/acme/model', false);
  });

  it('offers a card\'s missing media without a repository, and says what cannot be saved', async () => {
    getModelDocumentsMock.mockResolvedValue({ ...stored, backfill_available: false, card_media_missing: true });
    backfillMock.mockResolvedValue({
      dry_run: true,
      generated_at: 'now',
      models: [{
        model_id: 'llm/acme/model', outcome: 'skipped', reason: 'no_repo_id', message: 'No repository', files: [],
        card_media: {
          files: [
            { reference: 'a.png', url: 'https://example.com/a.png', size_bytes: 2048, media_type: 'image/png' },
            { reference: 'b.png', url: 'https://example.com/b.png', media_type: 'image/png' },
          ],
          total_bytes: 2048,
          unknown_size_files: 1,
          stored_files: 0,
          skipped: [{
            reference: 'http://localhost/x.png', url: 'http://localhost/x.png', code: 'blocked_address',
            message: 'This address is private',
          }],
        },
      }],
      file_count: 0, total_bytes: 0, skipped_models: 1, failed_models: 0, card_media_files: 2,
    });
    render(<ModelDocumentsPanel modelId="llm/acme/model" />);
    fireEvent.click(await screen.findByText('Check for missing card, license, code and card images'));
    expect(await screen.findByText(/Would save 2 image or media file/)).toHaveTextContent('2.0 KB and 1 of unknown size');
    expect(screen.getByText('http://localhost/x.png').parentElement).toHaveTextContent('This address is private');
    fireEvent.click(screen.getByText('Fetch them'));
    expect(backfillMock).toHaveBeenLastCalledWith('llm/acme/model', false);
  });

  it('shows the backend reason when a model cannot be backfilled', async () => {
    getModelDocumentsMock.mockResolvedValue(stored);
    backfillMock.mockResolvedValue({
      dry_run: true,
      generated_at: '',
      file_count: 0,
      total_bytes: 0,
      skipped_models: 1,
      failed_models: 0,
      models: [
        {
          model_id: 'llm/acme/model',
          outcome: 'skipped',
          reason: 'revision_unavailable',
          message: 'Revision abc of acme/model no longer exists on Hugging Face',
          files: [],
        },
      ],
    });
    render(<ModelDocumentsPanel modelId="llm/acme/model" />);
    fireEvent.click(await screen.findByText('Check for missing card, license, code and card images'));
    expect(await screen.findByText(/no longer exists on Hugging Face/)).toBeTruthy();
    expect(screen.queryByText('Fetch them')).toBeNull();
  });
});
