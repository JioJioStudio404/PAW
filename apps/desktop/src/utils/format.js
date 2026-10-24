// @ts-check
/**
 * Unified formatting utilities for file-size, date, speed, and numbers.
 *
 * @module format
 */

import { getDateTimeFormat } from './intl-cache.js';

/**
 * Get a Tailwind CSS text-color class based on latency value.
 *
 * Distinguishes UNTESTED (null/undefined → muted grey) from a MEASURED TIMEOUT
 * (delay ≤ 0 — mihomo records 0 for a timed-out probe — or the DELAY_INFINITE
 * sentinel ≥ 999999 → prominent red). Timeout uses `red-500`, deliberately
 * distinct from the `rose-400` "slow but reachable" tier (≥ 500ms).
 *
 * @param {number|null} [delay] - Latency in ms; null/undefined = untested; ≤0 or ≥999999 = timeout
 * @returns {string} Tailwind text color class name
 *
 * @example
 * getDelayColorClass(120);    // 'text-emerald-400'
 * getDelayColorClass(350);    // 'text-amber-400'
 * getDelayColorClass(800);    // 'text-rose-400'  (slow but reachable)
 * getDelayColorClass(0);      // 'text-red-500'   (measured timeout)
 * getDelayColorClass(null);   // 'text-[var(--jiojiopaw-text-tertiary)]' (untested)
 */
export function getDelayColorClass(delay) {
    switch (delayTier(delay)) {
        case 'untested': return 'text-[var(--jiojiopaw-text-tertiary)]';
        case 'timeout': return 'text-red-500'; // prominent, distinct from "slow"
        case 'fast': return 'text-emerald-400';
        case 'medium': return 'text-amber-400';
        default: return 'text-rose-400'; // slow but reachable
    }
}

/**
 * Latency severity tier — the single source of the thresholds shared by every latency-colour helper.
 * @param {number|null} [delay]
 * @returns {'untested'|'timeout'|'fast'|'medium'|'slow'}
 */
function delayTier(delay) {
    if (delay === null || delay === undefined) return 'untested';
    if (delay <= 0 || delay >= 999999) return 'timeout'; // mihomo records 0 for a timeout; ≥999999 = sentinel
    if (delay < 200) return 'fast';
    if (delay < 500) return 'medium';
    return 'slow';
}

/**
 * Border colour for the small severity "bar" placed next to a latency value.
 * Same tiers as {@link getDelayColorClass}, but as a border colour so a `border-r` renders the bar.
 * @param {number|null} [delay]
 * @returns {string} Tailwind border-color class
 */
export function getDelayBarClass(delay) {
    switch (delayTier(delay)) {
        case 'untested': return 'border-[var(--jiojiopaw-text-tertiary)]';
        case 'timeout': return 'border-red-500';
        case 'fast': return 'border-emerald-400';
        case 'medium': return 'border-amber-400';
        default: return 'border-rose-400';
    }
}

/**
 * Text colour for a latency value once its severity moved to the bar (scheme B): the number is
 * neutral, and only a measured timeout keeps prominent red.
 * @param {number|null} [delay]
 * @returns {string} Tailwind text-color class
 */
export function getDelayTextClass(delay) {
    switch (delayTier(delay)) {
        case 'untested': return 'text-[var(--jiojiopaw-text-tertiary)]';
        case 'timeout': return 'text-red-500';
        default: return 'text-[var(--text-secondary)]';
    }
}

/**
 * Full class fragment for a latency value (scheme D'): the coloured "bar" is a `border-r` placed
 * AFTER the value with a small gap. Because the value is right-aligned to the card edge, the bar lands
 * at a fixed x with a constant gap to every value (2-char 超时 … 6-char ms). Neutral/red value text.
 * Untested (null/undefined) shows NO bar — just muted text. Append after `text-xs tabular-nums …`.
 * @param {number|null} [delay]
 * @returns {string}
 */
export function getLatencyClass(delay) {
    if (delay === null || delay === undefined) return 'text-[var(--jiojiopaw-text-tertiary)]';
    return `border-r-[3px] pr-1.5 ${getDelayBarClass(delay)} ${getDelayTextClass(delay)}`;
}

/**
 * Format file size for subscription usage display (binary, base-1024).
 *
 * Retained as the name subscription code uses; {@link formatBytes} now carries the same
 * convention, so this is a thin alias rather than a second implementation.
 *
 * @param {number} bytes - Number of bytes
 * @returns {string} Formatted file size, e.g. "1.46 GB"
 *
 * @example
 * formatFileSize(1565873490); // "1.46 GB"
 * formatFileSize(0);          // "0 B"
 */
export function formatFileSize(bytes) {
    return formatBytes(bytes);
}

// ── Network-traffic helpers (binary, base-1024) ───────────────────────

const _NET_UNITS = ['B', 'KB', 'MB', 'GB', 'TB'];

/**
 * Format a byte count using binary (base-1024) units.
 *
 * `KB` here means 1024 B. Connection totals used to be formatted with SI (base-1000) while
 * subscription usage and the dashboard readout used base-1024, so the same transfer read
 * differently depending on the page; all of them now share this convention.
 *
 * @param {number} bytes - Number of bytes
 * @returns {string} Formatted value, e.g. "1.00 KB"
 *
 * @example
 * formatBytes(0);       // "0 B"
 * formatBytes(1024);    // "1.00 KB"
 * formatBytes(1048576); // "1.00 MB"
 */
export function formatBytes(bytes) {
    if (bytes === 0) return '0 B';

    const i = Math.min(
        Math.floor(Math.log(bytes) / Math.log(1024)),
        _NET_UNITS.length - 1,
    );

    return `${(bytes / Math.pow(1024, i)).toFixed(2)} ${_NET_UNITS[i]}`;
}

/**
 * Format a transfer speed in bytes-per-second.
 *
 * @param {number} bytesPerSecond - Speed in bytes/s
 * @returns {string} Formatted speed, e.g. "1.02 KB/s"
 *
 * @example
 * formatSpeed(0);    // "0 B/s"
 * formatSpeed(1024); // "1.02 KB/s"
 */
export function formatSpeed(bytesPerSecond) {
    return `${formatBytes(bytesPerSecond)}/s`;
}

/**
 * Format a transfer speed for the dashboard readout, bounded to at most 5 characters.
 *
 * The number is painted at 30px in a grid cell that can be as narrow as 72px (150% UI scale
 * divides the effective layout width, so a wider window does not rescue it), and an
 * unbreakable numeric string can neither wrap nor truncate — anything longer spills across
 * the gutter into the neighbouring column. Two decimals are kept below 100 so ordinary
 * readings look unchanged, then dropped, which caps the widest output at `99.99` / `1023`.
 *
 * Tiers are binary and include GB/s, so the number never has to grow a fifth integer digit.
 *
 * @param {number} bytesPerSecond - Speed in bytes/s
 * @returns {string} Formatted speed, e.g. "20.78 KB/s", "123 MB/s"
 *
 * @example
 * formatSpeedCompact(0);          // "0.00 B/s"
 * formatSpeedCompact(21278);      // "20.78 KB/s"
 * formatSpeedCompact(1073741824); // "1.00 GB/s"
 */
export function formatSpeedCompact(bytesPerSecond) {
    const units = ['B/s', 'KB/s', 'MB/s', 'GB/s'];
    let value = Number.isFinite(bytesPerSecond) && bytesPerSecond > 0 ? bytesPerSecond : 0;
    let unit = 0;
    while (value >= 1024 && unit < units.length - 1) {
        value /= 1024;
        unit += 1;
    }
    // Re-check the tier after rounding: without this, 1023.6 KB/s prints as "1024 KB/s" — a
    // number that belongs to the unit above it.
    if (value >= 100 && Math.round(value) >= 1024 && unit < units.length - 1) {
        value /= 1024;
        unit += 1;
    }
    return `${value.toFixed(value < 100 ? 2 : 0)} ${units[unit]}`;
}

// ── Time helpers ───────────────────────────────────────────────────────

const _MS_PER_MINUTE = 60_000;
const _MS_PER_HOUR   = 3_600_000;
const _MS_PER_DAY    = 86_400_000;

/**
 * Format a time interval in milliseconds to a compact human-readable string.
 *
 * Components are included only when non-zero, except that the smallest
 * displayed unit is always shown (even if zero) to indicate precision.
 *
 * @param {number} ms - Duration in milliseconds
 * @returns {string} Formatted duration, e.g. "1h 1m 5s"
 *
 * @example
 * formatDuration(0);        // "0s"
 * formatDuration(65000);    // "1m 5s"
 * formatDuration(3665000);  // "1h 1m 5s"
 * formatDuration(86400000); // "1d 0h 0m"
 */
export function formatDuration(ms) {
    const days    = Math.floor(ms / _MS_PER_DAY);
    const hours   = Math.floor((ms % _MS_PER_DAY) / _MS_PER_HOUR);
    const minutes = Math.floor((ms % _MS_PER_HOUR) / _MS_PER_MINUTE);
    const seconds = Math.floor((ms % _MS_PER_MINUTE) / 1000);

    if (days > 0) return `${days}d ${hours}h ${minutes}m ${seconds}s`;
    if (hours > 0) return `${hours}h ${minutes}m ${seconds}s`;
    if (minutes > 0) return `${minutes}m ${seconds}s`;
    return `${seconds}s`;
}

// ── Date helpers ───────────────────────────────────────────────────────

/** @type {Intl.DateTimeFormatOptions} */
const _DEFAULT_DATE_OPTIONS = {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
};

/**
 * Format a timestamp into a locale-aware date/time string.
 *
 * Uses a cached {@link Intl.DateTimeFormat} from {@link module:intl-cache}
 * so repeated calls with the same locale are essentially free.
 *
 * @param {number} timestamp - Unix epoch timestamp in milliseconds
 * @param {string} [locale] - BCP 47 locale tag (defaults to navigator.language)
 * @returns {string} Formatted date string
 *
 * @example
 * formatDate(Date.now());                  // "Apr 16, 2026, 10:30 AM"
 * formatDate(Date.now(), 'zh-CN');        // "2026年4月16日 上午10:30"
 */
export function formatDate(timestamp, locale) {
    const fmt = getDateTimeFormat(locale, _DEFAULT_DATE_OPTIONS);
    return fmt.format(timestamp);
}

/**
 * 版本号归一化:去掉首尾空白与前导 `v`/`V`,供版本比较使用。
 *
 * 单源化的理由:后端有的地方回 `v1.19.28`(GitHub tag),有的地方回 `1.19.28`(`mihomo -v`),
 * 直接 `!==` 会把同一个版本判成「有更新」。此前 settings.js 里有一份局部实现、main.js 的
 * 启动检查却是裸比较 —— 两边行为不一致。
 *
 * @param {unknown} value
 * @returns {string}
 */
export function normalizeVersion(value) {
    return String(value ?? '').trim().replace(/^v/i, '');
}
