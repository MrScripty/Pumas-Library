import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fireEvent, render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ValidationError } from '../../errors';
import { EngineGlyph } from './EngineGlyph';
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

  it('ships the Community Tokens logo as the unmodified, attributed 280 px PNG', () => {
    // A byte copy of the network's own file (CC BY-NC-ND 4.0: no derivatives);
    // the attribution beside it records the digest of exactly these bytes.
    const notice = readFileSync(publicFile('community-tokens-icon.LICENSE.txt'), 'utf8');
    expect(notice).toContain('Community Tokens logo © Economy of Wisdom Foundation, CC BY-NC-ND 4.0');
    expect(notice).toContain('https://github.com/economyofwisdom/communitytokens.org/blob/0985bc3/LICENSE-ARTWORK');
    expect(notice).toContain('https://creativecommons.org/licenses/by-nc-nd/4.0/');
    const bytes = readFileSync(publicFile(shippedSrc('community-tokens-icon.png')));
    expect(notice).toContain(`community-tokens-icon.png  sha256 ${createHash('sha256').update(bytes).digest('hex')}`);
    // A PNG whose header says 280 x 280.
    expect(bytes.subarray(0, 8).toString('hex')).toBe('89504e470d0a1a0a');
    expect(bytes.subarray(12, 16).toString('latin1')).toBe('IHDR');
    expect([bytes.readUInt32BE(16), bytes.readUInt32BE(20)]).toEqual([280, 280]);
    expect(monochromeMarkUrl(shippedSrc('community-tokens-icon.png'))).toBeNull();
  });

  it('draws a raster mark whole, never cropped to the circle', () => {
    const { container, rerender } = render(<EngineIcon src="./community-tokens-icon.png" onError={vi.fn()} />);
    expect(container.querySelector('img')).toHaveClass('raster');
    rerender(<EngineIcon src="./torch-icon.svg" onError={vi.fn()} />);
    expect(container.querySelector('img')).not.toHaveClass('raster');
  });

  it('ships the two-tone Strata mark as unmodified, attributed, inert drawing only', () => {
    // Byte copies of Strata's own files, so their C2PA metadata stays valid;
    // the MIT attribution sits beside them and records each file's digest.
    const notice = readFileSync(publicFile('strata-icon.LICENSE.txt'), 'utf8');
    expect(notice).toContain('Copyright (c) 2026 Niko1221 and the Strata contributors');
    const allowed: Record<string, ReadonlySet<string>> = {
      svg: new Set(['width', 'height', 'viewBox', 'fill', 'xmlns', 'xmlns:c2pa']),
      metadata: new Set(),
      manifest: new Set(),
      rect: new Set(['x', 'y', 'width', 'height', 'rx', 'fill']),
    };
    for (const image of ['strata-icon.svg', 'strata-icon-dark.svg']) {
      const bytes = readFileSync(publicFile(shippedSrc(image)));
      expect(notice).toContain(`${image.padEnd(22)}sha256 ${createHash('sha256').update(bytes).digest('hex')}`);
      const doc = new DOMParser().parseFromString(bytes.toString('utf8'), 'image/svg+xml');
      expect(doc.getElementsByTagName('parsererror')).toHaveLength(0);
      for (const element of [doc.documentElement, ...doc.documentElement.querySelectorAll('*')]) {
        const permitted = allowed[element.localName];
        expect(permitted, `<${element.localName}> in ${image}`).toBeDefined();
        for (const attribute of element.getAttributeNames()) {
          expect(permitted?.has(attribute), `${attribute} on <${element.localName}> in ${image}`).toBe(true);
        }
        const fill = element.getAttribute('fill');
        if (fill !== null) expect(fill).toMatch(/^(none|#[0-9a-f]{6})$/);
      }
      // The C2PA manifest is base64 data, nothing a renderer acts on.
      const manifest = doc.getElementsByTagNameNS('http://c2pa.org/manifest', 'manifest');
      expect(manifest).toHaveLength(1);
      expect(manifest[0]?.textContent).toMatch(/^[A-Za-z0-9+/]+=*$/);
      expect(monochromeMarkUrl(shippedSrc(image))).toBeNull();
    }
  });
});

describe('EngineGlyph', () => {
  it('falls back to the monogram when an image fails and tries the other theme image afresh', () => {
    const glyph = (src: string) => (
      <EngineGlyph provider="strata" iconSrc={src} label="Strata" state="stopped" />
    );
    const { container, rerender } = render(glyph('./strata-icon.svg'));
    fireEvent.error(container.querySelector('img') as HTMLImageElement);
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('.engine')).toHaveClass('noimg');
    rerender(glyph('./strata-icon-dark.svg'));
    expect(container.querySelector('img')).toHaveAttribute('src', './strata-icon-dark.svg');
  });
});
