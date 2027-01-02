import { runInNewContext } from 'node:vm';
import { build } from 'vite';
import { expect, it } from 'vitest';

it('parses in the worker the app is built with', async () => {
  const built = await build({
    configFile: 'vite.config.ts',
    logLevel: 'silent',
    build: { write: false, minify: false, rolldownOptions: { input: 'src/components/markdown/useParsedDocument.ts' } },
  });
  const files = 'output' in built ? built.output : [];
  const worker = files.find((file) => file.fileName.includes('parseDocument.worker'));
  const code = worker?.type === 'asset' ? String(worker.source) : worker?.code;
  expect(code).toBeTruthy();

  // A worker has no `document`, which some packages' builds for pages need.
  const answers: unknown[] = [];
  const self: { onmessage?: (event: { data: string }) => void; postMessage: (answer: unknown) => void } = {
    postMessage: (answer) => answers.push(answer),
  };
  runInNewContext(code ?? '', { self, structuredClone });
  self.onmessage?.({ data: 'caf&eacute; &starf;' });
  expect(JSON.stringify(answers)).toContain('caf\u00e9 \u2605');
}, 60_000);
