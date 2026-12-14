import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fireEvent, render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { EngineIcon } from './EngineIcon';
import { engineIconSrc, monochromeMarkUrl } from './engines';

const publicFile = (src: string) => path.resolve(__dirname, '../../../public', src.replace(/^\.\//, ''));
/** Engines whose shipped icon is a single-colour mark that follows the theme. */
const MONOCHROME_ENGINES = ['ollama', 'llama-cpp', 'onnx-runtime'];

describe('EngineIcon', () => {
  it('paints the shipped single-colour marks through a mask so they follow the theme', () => {
    for (const appId of MONOCHROME_ENGINES) {
      const src = engineIconSrc(appId);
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
    const { container } = render(<EngineIcon src={engineIconSrc('torch')} onError={onError} />);
    const image = container.querySelector('img');
    expect(image).toHaveAttribute('src', './torch-icon.svg');
    expect(image).toHaveAttribute('alt', '');
    fireEvent.error(image as HTMLImageElement);
    expect(onError).toHaveBeenCalledTimes(1);
    expect(monochromeMarkUrl(engineIconSrc('some-plugin'))).toBeNull();
  });

  it('ships each monochrome mark as an attributed currentColor SVG', () => {
    for (const appId of MONOCHROME_ENGINES) {
      const svg = readFileSync(publicFile(engineIconSrc(appId)), 'utf8');
      expect(svg).toMatch(/^<!-- [^\n]+ mark from https:\/\/github\.com\//);
      expect(svg).toContain('fill="currentColor"');
      expect(svg).not.toMatch(/fill="#|fill="black"/);
    }
  });

  it('ships each monochrome mark as inert drawing only', () => {
    for (const appId of MONOCHROME_ENGINES) {
      const svg = readFileSync(publicFile(engineIconSrc(appId)), 'utf8');
      // The attribution comment names URLs; the drawing after it must not reference anything.
      const drawing = svg.replace(/^<!--[\s\S]*?-->\s*/, '');
      expect(drawing).toMatch(/^<svg [^>]*fill="currentColor"/);
      // No script, external reference, embedded style or font: the mask carries shape only.
      expect(drawing).not.toMatch(/<script|<style|<foreignObject|<image|<use|<font|href=|url\(|@import|\son[a-z]+=/i);
      expect(drawing).not.toMatch(/(fill|stroke)="(?!currentColor")[^"]*"/);
    }
  });
});
