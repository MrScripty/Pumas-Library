import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fireEvent, render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { EngineIcon } from './EngineIcon';
import { engineIconSrc, isMonochromeIcon } from './engines';

const publicFile = (src: string) => path.resolve(__dirname, '../../../public', src.replace(/^\.\//, ''));

describe('EngineIcon', () => {
  it('paints the shipped single-colour marks through a mask so they follow the theme', () => {
    for (const appId of ['ollama', 'llama-cpp']) {
      const src = engineIconSrc(appId);
      expect(isMonochromeIcon(src)).toBe(true);
      const { container, unmount } = render(<EngineIcon src={src} />);
      expect(container.querySelector('img')).toBeNull();
      const mark = container.querySelector('.engine-mark');
      expect(mark).toHaveAttribute('data-icon', src);
      expect(mark).toHaveAttribute('aria-hidden', 'true');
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
    expect(isMonochromeIcon(engineIconSrc('some-plugin'))).toBe(false);
  });

  it('ships each monochrome mark as an attributed currentColor SVG', () => {
    for (const appId of ['ollama', 'llama-cpp']) {
      const svg = readFileSync(publicFile(engineIconSrc(appId)), 'utf8');
      expect(svg).toMatch(/^<!-- \S+ mark from https:\/\/github\.com\//);
      expect(svg).toContain('fill="currentColor"');
      expect(svg).not.toMatch(/fill="#|fill="black"/);
    }
  });
});
