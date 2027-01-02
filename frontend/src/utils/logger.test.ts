import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const METHODS = ['trace', 'log', 'info', 'warn', 'error'] as const;

describe('logger', () => {
  let written: string[];

  beforeEach(() => {
    vi.resetModules();
    localStorage.clear();
    written = [];
    for (const method of METHODS) {
      vi.spyOn(console, method).mockImplementation((line: string) => { written.push(`${method}: ${line}`); });
    }
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllEnvs();
    localStorage.clear();
  });

  it('writes the backend line format with its extra values', async () => {
    const { getLogger } = await import('./logger');
    const error = new TypeError('offline');
    const consoleError = vi.spyOn(console, 'error');
    getLogger('AppIndicator').error('Fetch failed', error);

    expect(consoleError).toHaveBeenCalledExactlyOnceWith(
      expect.stringMatching(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d - AppIndicator - ERROR - Fetch failed$/),
      error
    );
  });

  it('starts at info, and at debug in development', async () => {
    const production = (await import('./logger')).getLogger('Probe');
    production.debug('hidden');
    production.info('shown');
    expect(written).toEqual([expect.stringMatching(/^info: .* - INFO - shown$/)]);

    vi.resetModules();
    vi.stubEnv('MODE', 'development');
    const development = (await import('./logger')).getLogger('Probe');
    written = [];
    development.trace('hidden');
    development.debug('shown');
    expect(written).toEqual([expect.stringMatching(/^log: .* - DEBUG - shown$/)]);
  });

  it('applies a new level to loggers that already exist', async () => {
    const { getLogger, setLogLevel } = await import('./logger');
    const logger = getLogger('Probe');

    setLogLevel('warn');
    logger.info('hidden');
    logger.warn('shown');
    logger.error('shown');
    expect(written).toHaveLength(2);

    setLogLevel('silent');
    logger.error('hidden');
    expect(written).toHaveLength(2);

    setLogLevel('trace');
    logger.trace('shown');
    expect(written).toHaveLength(3);
  });

  it('gives one logger per name, with one prefix', async () => {
    const { getLogger } = await import('./logger');
    expect(getLogger('Shared')).toBe(getLogger('Shared'));
    getLogger('Shared').info('once');
    expect(written[0]?.match(/Shared/g)).toHaveLength(1);
  });

  it('records levels in storage, but starts from the default again', async () => {
    const first = await import('./logger');
    first.getLogger('Probe');
    first.setLogLevel('error');
    expect(localStorage.getItem('loglevel:PumasLibrary')).toBe('ERROR');
    expect(localStorage.getItem('loglevel:Probe')).toBe('ERROR');

    vi.resetModules();
    const second = await import('./logger');
    second.getLogger('Probe').info('shown');
    expect(written).toHaveLength(1);
    expect(localStorage.getItem('loglevel:Probe')).toBe('INFO');
  });

  it('works when storage is blocked', async () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new DOMException('blocked'); });
    const { getLogger } = await import('./logger');
    getLogger('Probe').info('shown');
    expect(written).toHaveLength(1);
  });
});
