import { useEffect, useState } from 'react';
import type { ParsedDocument } from './parseDocument';

/** Real cards take well under a second. */
export const PARSE_TIMEOUT_MS = 10_000;

/** Parse in a worker of its own; `done` is called once, unless stopped. */
function parseInWorker(markdown: string, done: (parsed: ParsedDocument) => void): () => void {
  const worker = new Worker(new URL('./parseDocument.worker.ts', import.meta.url), { type: 'module' });
  const finish = (parsed: ParsedDocument) => {
    stop();
    done(parsed);
  };
  const timer = setTimeout(
    () => finish({ refusal: 'This text takes too long to format, so it is shown as written.' }),
    PARSE_TIMEOUT_MS,
  );
  const stop = () => {
    clearTimeout(timer);
    worker.onmessage = null;
    worker.onerror = null;
    worker.terminate();
  };
  worker.onmessage = (event: MessageEvent<ParsedDocument>) => finish(event.data);
  worker.onerror = () => finish({ refusal: 'This text could not be formatted, so it is shown as written.' });
  worker.postMessage(markdown);
  return stop;
}

/**
 * The parsed document, or null until it is ready. A changed text keeps the
 * last result until its own arrives.
 */
export function useParsedDocument(markdown: string): ParsedDocument | null {
  const [parsed, setParsed] = useState<ParsedDocument | null>(null);
  useEffect(() => parseInWorker(markdown, setParsed), [markdown]);
  return parsed;
}
