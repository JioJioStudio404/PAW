// @ts-check
/**
 * Logging system with colored console output.
 *
 * Architecture:
 *   Logger (abstract base)  <-  ConsoleLogger
 *   Registry (Map)          <-  factory + global level control
 *
 * @module logger
 */

// ---------------------------------------------------------------------------
// Log levels
// ---------------------------------------------------------------------------

/** @type {Record<string, number>} */
const LOG_LEVELS = { debug: 0, info: 1, warn: 2, error: 3, off: 4 };

/**
 * Resolve a level name/number to its numeric value.
 * @param {string|number} level
 * @returns {number}
 */
function resolveLevel(level) {
    if (typeof level === 'number') return level;
    return LOG_LEVELS[level] ?? LOG_LEVELS.info;
}

// ---------------------------------------------------------------------------
// Abstract base Logger (template method pattern)
// ---------------------------------------------------------------------------

/**
 * Abstract base logger. Subclasses override `_write()` to implement output.
 * Provides the template method pattern: `debug/info/warn/error` all funnel
 * through `_dispatch()` which checks the level and delegates to `_write()`.
 */
class Logger {
    /**
     * @param {string} name
     * @param {'debug'|'info'|'warn'|'error'} [level='info']
     */
    constructor(name, level = 'info') {
        this.name = name;
        this.level = resolveLevel(level);
    }

    /**
     * Template method — subclasses override this to produce actual output.
     * @param {'debug'|'info'|'warn'|'error'} _level
     * @param {string} _prefix
     * @param {*[]} _args
     * @protected
     */
    _write(_level, _prefix, _args) {
        // Default: no-op. Subclasses provide real output.
    }

    /**
     * Internal dispatch. Returns empty string so log calls can be used
     * in expressions without side effects.
     *
     * @param {'debug'|'info'|'warn'|'error'} level
     * @param {*[]} args
     * @returns {string}
     * @private
     */
    _dispatch(level, args) {
        if (LOG_LEVELS[level] < this.level) return '';
        const ts = new Date().toISOString().slice(11, 23);
        const prefix = `[${ts}][${level.toUpperCase()}][${this.name}]`;
        this._write(level, prefix, args);
        return '';
    }

    /** Log at debug level */
    debug(/** @type {...*} */ ...args) { return this._dispatch('debug', args); }

    /** Log at info level */
    info(/** @type {...*} */ ...args)  { return this._dispatch('info', args); }

    /** Log at warn level */
    warn(/** @type {...*} */ ...args)  { return this._dispatch('warn', args); }

    /** Log at error level */
    error(/** @type {...*} */ ...args) { return this._dispatch('error', args); }

    /**
     * Check whether a given level would be logged.
     * @param {'debug'|'info'|'warn'|'error'} level
     * @returns {boolean}
     */
    shouldLog(level) {
        return LOG_LEVELS[level] >= this.level;
    }
}

// ---------------------------------------------------------------------------
// Console logger — colored prefix output
// ---------------------------------------------------------------------------

/** @type {Record<string, string>} */
const CONSOLE_STYLES = {
    debug: 'color:#6b7280;font-weight:bold',
    info:  'color:#3b82f6;font-weight:bold',
    warn:  'color:#f59e0b;font-weight:bold',
    error: 'color:#ef4444;font-weight:bold',
};

// ---------------------------------------------------------------------------
// error 也进应用日志
// ---------------------------------------------------------------------------
//
// 打包版没有 devtools ⇒ 只写 console 的 error **等于不存在**。M-24 的第五次真机里,
// 最关键的判别串(`tun_kill_*`)正是走了 `tunLogger.error` 这条只进 console 的路,才让人把
// 「清理失败」误读成「清理成功」。⇒ 选定模块的 error 同时交给应用日志(运行日志页)。
//
// ⚠ 汇点在运行时注册(`setAppLogSink`),不在这里 import —— 否则 logger ⇄ backend-events 成环。
// ⚠ 只接选定模块:全量接入会让一次网络抖动刷满运行日志页。同一行 5 秒内只进一次。

/** 哪些 logger 的 error 同时进应用日志。 */
const APP_LOG_MODULES = new Set(['TUN']);
const APP_LOG_DEDUP_MS = 5000;
/** @type {((text: string) => void) | null} */
let _appLogSink = null;
/** @type {Map<string, number>} */
const _recentAppLogLines = new Map();

/** @param {((text: string) => void) | null} sink */
export function setAppLogSink(sink) {
    _appLogSink = sink;
}

/** @param {unknown} value @returns {string} */
function describe(value) {
    if (value instanceof Error) return value.message;
    if (typeof value === 'string') return value;
    try {
        return JSON.stringify(value);
    } catch {
        return String(value);
    }
}

/**
 * @param {string} name
 * @param {*[]} args
 * @param {number} [now]
 */
export function forwardErrorToAppLog(name, args, now = Date.now()) {
    if (!_appLogSink || !APP_LOG_MODULES.has(name)) return;
    const text = `${name}: ${args.map(describe).join(' ')}`;
    const last = _recentAppLogLines.get(text);
    if (last !== undefined && now - last < APP_LOG_DEDUP_MS) return;
    _recentAppLogLines.set(text, now);
    if (_recentAppLogLines.size > 200) _recentAppLogLines.clear();
    _appLogSink(text);
}

class ConsoleLogger extends Logger {
    /**
     * @param {'debug'|'info'|'warn'|'error'} level
     * @param {string} prefix
     * @param {*[]} args
     */
    _write(level, prefix, args) {
        const style = CONSOLE_STYLES[level] || CONSOLE_STYLES.info;
        /** @type {'log'|'info'|'warn'|'error'} */
        const method = level === 'debug' ? 'log' : level;
        if (typeof console[method] === 'function') {
            console[method](`%c${prefix}`, style, ...args);
        }
        if (level === 'error') forwardErrorToAppLog(this.name, args);
    }
}

// ---------------------------------------------------------------------------
// Logger registry — centralized instance management
// ---------------------------------------------------------------------------

/** @type {Map<string, Logger>} */
const _registry = new Map();

/**
 * Create (or retrieve) a named logger and register it.
 *
 * @param {string}   name           Unique logger identifier
 * @param {'debug'|'info'|'warn'|'error'} [level='info']  Default log level
 * @returns {Logger}
 */
function createLogger(name, level = 'info') {
    if (_registry.has(name)) return /** @type {Logger} */ (_registry.get(name));
    const logger = new ConsoleLogger(name, level);
    _registry.set(name, logger);
    return logger;
}

/**
 * Retrieve a previously created logger by name.
 *
 * @param {string} name
 * @returns {Logger|undefined}
 */
function getLogger(name) {
    return _registry.get(name);
}

/**
 * Set the log level on every registered logger.
 *
 * @param {'debug'|'info'|'warn'|'error'|'off'} level
 */
function setGlobalLevel(level) {
    const numeric = resolveLevel(level);
    for (const logger of _registry.values()) {
        logger.level = numeric;
    }
}

// ---------------------------------------------------------------------------
// Pre-built module-level logger instances
// ---------------------------------------------------------------------------

/** API communication */
export const apiLogger        = createLogger('API',          'info');

/** WebSocket connections */
export const wsLogger         = createLogger('WebSocket',    'info');

/** UI rendering and interaction */
export const uiLogger         = createLogger('UI',           'info');

/** Internationalization */
export const i18nLogger       = createLogger('I18n',         'info');

/** Core configuration management */
export const coreLogger       = createLogger('Core',         'info');

/** Rule processing */
export const rulesLogger      = createLogger('Rules',        'info');

/** Settings management */
export const settingsLogger   = createLogger('Settings',     'info');

/** Connection monitoring */
export const connectionsLogger = createLogger('Connections', 'info');

/** Traffic charts (verbose — default warn to reduce noise) */
export const trafficLogger    = createLogger('Traffic',      'warn');

/** System tray */
export const trayLogger       = createLogger('Tray',         'info');

/** TUN mode */
export const tunLogger        = createLogger('TUN',          'info');

/** DNS configuration */
export const dnsLogger        = createLogger('DNS',          'info');

/** Proxy modes */
export const modesLogger      = createLogger('Modes',        'info');

/** Proxy nodes */
export const proxyLogger      = createLogger('Proxy',        'info');

/** Theme management */
export const themeLogger      = createLogger('Theme',        'info');

/** Cache layer */
export const cacheLogger      = createLogger('Cache',        'info');

/** Navigation */
export const navLogger        = createLogger('Nav',          'info');

/** Advanced settings */
export const advancedLogger   = createLogger('Advanced',     'info');

/** System proxy */
export const sysproxyLogger   = createLogger('SysProxy',     'info');

/** Node wheel / selector */

/** Proxy memory */
export const proxyMemoryLogger = createLogger('ProxyMemory', 'info');
export const observedGroupLogger = createLogger('ObservedGroup', 'info');

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

export { createLogger, getLogger, setGlobalLevel };
