/**
 * jsdom has no workers: documents are parsed where the test runs, by the
 * same code. Import this from a test that shows Markdown.
 */
import { vi } from 'vitest';
import { parseDocument, type ParsedDocument } from '../components/markdown/parseDocument';

vi.stubGlobal('Worker', class {
  onmessage: ((event: { data: ParsedDocument }) => void) | null = null;
  onerror: (() => void) | null = null;
  postMessage(markdown: string) {
    this.onmessage?.({ data: structuredClone(parseDocument(markdown)) });
  }
  terminate() {
    this.onmessage = null;
  }
});
