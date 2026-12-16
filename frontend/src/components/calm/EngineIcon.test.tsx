import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fireEvent, render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ValidationError } from '../../errors';
import { EngineIcon } from './EngineIcon';
import { engineIconSrc, monochromeMarkUrl } from './engines';

const publicFile = (src: string) => path.resolve(__dirname, '../../../public', src.replace(/^\.\//, ''));
/** Shipped engine images that are single-colour marks following the theme. */
const MONOCHROME_IMAGES = ['ollama-icon.svg', 'llama-cpp-icon.svg', 'onnx-runtime-icon.svg'];

function shippedSrc(image: string): string {
  const src = engineIconSrc(image);
  if (!src) throw new ValidationError(`${image} is not a shipped image name`, 'engine_image');
  return src;
}

describe('engineIconSrc', () => {
  it('loads the image the backend names from the shipped images, or none for a monogram', () => {
    expect(engineIconSrc('torch-icon.svg')).toBe('./torch-icon.svg');
    expect(engineIconSrc('basalt-icon.svg')).toBe('./basalt-icon.svg');
    expect(engineIconSrc(undefined)).toBeNull();
    expect(engineIconSrc(null)).toBeNull();
    expect(engineIconSrc('')).toBeNull();
  });

  it('refuses a name that would reach outside the shipped images', () => {
    for (const image of ['../secret.svg', '/etc/passwd', 'icons/torch.svg', 'https://example.com/x.svg',
      'data:image/svg+xml,<svg/>', '.hidden.svg', 'a\\b.svg']) {
      expect(engineIconSrc(image), image).toBeNull();
    }
  });
});

describe('EngineIcon', () => {
  it('paints the shipped single-colour marks through a mask so they follow the theme', () => {
    for (const image of MONOCHROME_IMAGES) {
      const src = shippedSrc(image);
      const markUrl = monochromeMarkUrl(src);
      // A data: URL needs no fetch, so a file:// page (the packaged app) paints it too.
      expect(markUrl).toBe(`data:image/svg+xml,${encodeURIComponent(readFileSync(publicFile(src), 'utf8'))}`);
      const { container, unmount } = render(<EngineIcon src={src} />);
      expect(container.querySelector('img')).toBeNull();
      const mark = container.querySelector<HTMLElement>('.engine-mark');
      expect(mark).toHaveAttribute('data-icon', src);
      expect(mark).toHaveAttribute('aria-hidden', 'true');
      expect(mark?.getAttribute('style')).toContain('data:image/svg+xml,');
      unmount();
    }
  });

  it('shows any other icon as an image in its own colours and reports a failed load', () => {
    const onError = vi.fn();
    const { container } = render(<EngineIcon src={shippedSrc('torch-icon.svg')} onError={onError} />);
    const image = container.querySelector('img');
    expect(image).toHaveAttribute('src', './torch-icon.svg');
    expect(image).toHaveAttribute('alt', '');
    fireEvent.error(image as HTMLImageElement);
    expect(onError).toHaveBeenCalledTimes(1);
    expect(monochromeMarkUrl(shippedSrc('basalt-icon.svg'))).toBeNull();
    expect(monochromeMarkUrl(shippedSrc('some-plugin-icon.svg'))).toBeNull();
  });

  it('ships each monochrome mark as an attributed currentColor SVG', () => {
    for (const image of MONOCHROME_IMAGES) {
      const svg = readFileSync(publicFile(shippedSrc(image)), 'utf8');
      expect(svg).toMatch(/^<!-- [^\n]+ mark from https:\/\/github\.com\//);
      expect(svg).toContain('fill="currentColor"');
      expect(svg).not.toMatch(/fill="#|fill="black"/);
    }
  });

  it('ships each monochrome mark as well-formed, inert drawing only', () => {
    // Allowlist, not denylist: the mask may carry shapes and nothing else, so no
    // script, external reference, style, font or literal colour can slip in.
    const allowed: Record<string, ReadonlySet<string>> = {
      svg: new Set(['xmlns', 'viewBox', 'fill']),
      path: new Set(['d', 'fill', 'fill-opacity', 'fill-rule', 'clip-rule']),
    };
    for (const image of MONOCHROME_IMAGES) {
      const svg = readFileSync(publicFile(shippedSrc(image)), 'utf8');
      const doc = new DOMParser().parseFromString(svg, 'image/svg+xml');
      // A malformed file (e.g. `--` inside the attribution comment) would paint a blank mask.
      expect(doc.getElementsByTagName('parsererror')).toHaveLength(0);
      // Outside the drawing there is exactly one node: the attribution comment.
      const outsideRoot = [...doc.childNodes].filter((node) => node !== doc.documentElement);
      expect(outsideRoot.map((node) => node.nodeType)).toEqual([Node.COMMENT_NODE]);
      expect(doc.documentElement.getAttribute('fill')).toBe('currentColor');
      for (const element of [doc.documentElement, ...doc.documentElement.querySelectorAll('*')]) {
        const permitted = allowed[element.localName];
        expect(permitted, `<${element.localName}> in ${image}`).toBeDefined();
        for (const attribute of element.getAttributeNames()) {
          expect(permitted?.has(attribute), `${attribute} on <${element.localName}> in ${image}`).toBe(true);
        }
        // Inside the drawing, only elements and layout whitespace: no text, CDATA or instructions.
        const strays = [...element.childNodes].filter(
          (node) => node.nodeType !== Node.ELEMENT_NODE && !(node.nodeType === Node.TEXT_NODE && !node.textContent?.trim()),
        );
        expect(strays.map((node) => node.nodeName), `non-element content in ${image}`).toEqual([]);
        const fill = element.getAttribute('fill');
        if (fill !== null) expect(['currentColor', 'none']).toContain(fill);
      }
    }
  });
});
