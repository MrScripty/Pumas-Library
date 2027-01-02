/**
 * Frontend logging: level filtering and the backend's line format over the console.
 *
 * Usage:
 *   import { getLogger } from '../utils/logger';
 *
 *   const logger = getLogger('AppIndicator');
 *   logger.info("Component mounted");
 *   logger.error("Failed to fetch data", error);
 */

const LEVELS = ['trace', 'debug', 'info', 'warn', 'error', 'silent'] as const;

export type LogLevel = (typeof LEVELS)[number];
type LogMethod = (message: string, ...args: unknown[]) => void;
export type Logger = Record<Exclude<LogLevel, 'silent'>, LogMethod>;

const ROOT_LOGGER_NAME = 'PumasLibrary';

const loggers = new Map<string, Logger>();
let currentLevel: LogLevel = import.meta.env.MODE === 'development' ? 'debug' : 'info';

/** Records a logger's level where the browser's developer tools show it. */
function persistLevel(loggerName: string): void {
  try {
    window.localStorage.setItem(`loglevel:${loggerName}`, currentLevel.toUpperCase());
  } catch {
    // Storage can be blocked or full; logging works without the record.
  }
}

persistLevel(ROOT_LOGGER_NAME);

function createLogger(componentName: string): Logger {
  const method = (level: keyof Logger): LogMethod => (message, ...args) => {
    if (LEVELS.indexOf(level) < LEVELS.indexOf(currentLevel)) return;
    const timestamp = new Date().toISOString().replace('T', ' ').slice(0, 19);
    // console.log, because developer tools hide console.debug by default.
    const write = level === 'debug' ? 'log' : level;
    // eslint-disable-next-line no-console -- the one place that writes to the console
    console[write](`${timestamp} - ${componentName} - ${level.toUpperCase()} - ${message}`, ...args);
  };
  return {
    trace: method('trace'),
    debug: method('debug'),
    info: method('info'),
    warn: method('warn'),
    error: method('error'),
  };
}

/**
 * Get a logger instance for a component
 *
 * @param componentName - Name of the component (e.g., 'AppIndicator', 'VersionSelector')
 * @returns The one logger of that name
 *
 * @example
 * const logger = getLogger('AppIndicator');
 * logger.debug('Hover state changed', { isHovered: true });
 * logger.info('State transition', { from: 'offline', to: 'running' });
 * logger.warn('Performance issue', { renderTime: 150 });
 * logger.error('Operation failed', error);
 */
export function getLogger(componentName: string): Logger {
  let logger = loggers.get(componentName);
  if (!logger) {
    logger = createLogger(componentName);
    loggers.set(componentName, logger);
    persistLevel(componentName);
  }
  return logger;
}

/**
 * Set global log level for all loggers
 *
 * @param level - Log level: 'trace' | 'debug' | 'info' | 'warn' | 'error' | 'silent'
 *
 * @example
 * setLogLevel('warn'); // Only show warnings and errors
 */
export function setLogLevel(level: LogLevel): void {
  currentLevel = level;
  [ROOT_LOGGER_NAME, ...loggers.keys()].forEach(persistLevel);
}

export default getLogger;
