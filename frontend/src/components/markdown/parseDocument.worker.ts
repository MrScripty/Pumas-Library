import { parseDocument } from './parseDocument';

self.onmessage = (event: MessageEvent<string>) => {
  self.postMessage(parseDocument(event.data));
};
