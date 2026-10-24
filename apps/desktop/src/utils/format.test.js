import { describe, it, expect } from 'vitest';
import { getDelayColorClass, getDelayBarClass, getDelayTextClass, getLatencyClass, formatFileSize, formatBytes, formatSpeed, formatSpeedCompact, formatDuration } from './format.js';

describe('getDelayColorClass', () => {
    it('returns tertiary (untested) for null', () => expect(getDelayColorClass(null)).toBe('text-[var(--jiojiopaw-text-tertiary)]'));
    it('returns tertiary (untested) for undefined', () => expect(getDelayColorClass(undefined)).toBe('text-[var(--jiojiopaw-text-tertiary)]'));
    it('returns red (timeout) for 0', () => expect(getDelayColorClass(0)).toBe('text-red-500'));
    it('returns red (timeout) for negative', () => expect(getDelayColorClass(-1)).toBe('text-red-500'));
    it('returns red (timeout) for 999999+', () => expect(getDelayColorClass(999999)).toBe('text-red-500'));
    it('returns emerald for < 200', () => expect(getDelayColorClass(120)).toBe('text-emerald-400'));
    it('returns emerald for 199', () => expect(getDelayColorClass(199)).toBe('text-emerald-400'));
    it('returns amber for 200', () => expect(getDelayColorClass(200)).toBe('text-amber-400'));
    it('returns amber for 499', () => expect(getDelayColorClass(499)).toBe('text-amber-400'));
    it('returns rose for 500', () => expect(getDelayColorClass(500)).toBe('text-rose-400'));
    it('returns rose for 800', () => expect(getDelayColorClass(800)).toBe('text-rose-400'));
    it('boundary: 1', () => expect(getDelayColorClass(1)).toBe('text-emerald-400'));
});

describe('getDelayBarClass (scheme B · severity bar border colour)', () => {
    it('untested → tertiary border', () => expect(getDelayBarClass(null)).toBe('border-[var(--jiojiopaw-text-tertiary)]'));
    it('timeout → red border for 0', () => expect(getDelayBarClass(0)).toBe('border-red-500'));
    it('timeout → red border for negative', () => expect(getDelayBarClass(-1)).toBe('border-red-500'));
    it('fast (<200) → emerald border', () => expect(getDelayBarClass(120)).toBe('border-emerald-400'));
    it('medium (200–499) → amber border', () => expect(getDelayBarClass(200)).toBe('border-amber-400'));
    it('slow (≥500) → rose border', () => expect(getDelayBarClass(800)).toBe('border-rose-400'));
});

describe('getDelayTextClass (neutral value text, timeout stays red)', () => {
    it('untested → tertiary', () => expect(getDelayTextClass(null)).toBe('text-[var(--jiojiopaw-text-tertiary)]'));
    it('timeout → red', () => expect(getDelayTextClass(0)).toBe('text-red-500'));
    it('fast → neutral secondary', () => expect(getDelayTextClass(120)).toBe('text-[var(--text-secondary)]'));
    it('slow → neutral secondary (not rose)', () => expect(getDelayTextClass(800)).toBe('text-[var(--text-secondary)]'));
});

describe('getLatencyClass (full bar+text fragment)', () => {
    it('untested → muted text, NO bar', () => expect(getLatencyClass(null)).toBe('text-[var(--jiojiopaw-text-tertiary)]'));
    it('undefined → muted text, NO bar', () => expect(getLatencyClass(undefined)).toBe('text-[var(--jiojiopaw-text-tertiary)]'));
    it('fast → emerald bar + neutral text', () => expect(getLatencyClass(120)).toBe('border-r-[3px] pr-1.5 border-emerald-400 text-[var(--text-secondary)]'));
    it('timeout → red bar + red text', () => expect(getLatencyClass(-1)).toBe('border-r-[3px] pr-1.5 border-red-500 text-red-500'));
    it('slow → rose bar + neutral text', () => expect(getLatencyClass(800)).toBe('border-r-[3px] pr-1.5 border-rose-400 text-[var(--text-secondary)]'));
});

describe('formatFileSize', () => {
    it('0 bytes', () => expect(formatFileSize(0)).toBe('0 B'));
    it('500 bytes', () => expect(formatFileSize(500)).toBe('500.00 B'));
    it('1024 bytes = 1.00 KB', () => expect(formatFileSize(1024)).toBe('1.00 KB'));
    it('1.46 GB', () => expect(formatFileSize(1565873490)).toBe('1.46 GB'));
    it('1.00 MB', () => expect(formatFileSize(1048576)).toBe('1.00 MB'));
    it('1.00 TB', () => expect(formatFileSize(1099511627776)).toBe('1.00 TB'));
    it('negative produces NaN result', () => expect(formatFileSize(-1)).toBe('NaN undefined'));
});

describe('formatBytes (binary)', () => {
    it('0 bytes', () => expect(formatBytes(0)).toBe('0 B'));
    it('999 bytes', () => expect(formatBytes(999)).toBe('999.00 B'));
    it('1000 bytes stays in B (1 KB is 1024)', () => expect(formatBytes(1000)).toBe('1000.00 B'));
    it('1024 bytes = 1.00 KB', () => expect(formatBytes(1024)).toBe('1.00 KB'));
    it('1.00 MB for 1048576', () => expect(formatBytes(1048576)).toBe('1.00 MB'));
    it('matches formatFileSize (single convention)', () => expect(formatBytes(1565873490)).toBe('1.46 GB'));
});

describe('formatSpeed', () => {
    it('0 B/s', () => expect(formatSpeed(0)).toBe('0 B/s'));
    it('1000 B/s stays in B/s', () => expect(formatSpeed(1000)).toBe('1000.00 B/s'));
    it('1.00 KB/s', () => expect(formatSpeed(1024)).toBe('1.00 KB/s'));
});

describe('formatSpeedCompact', () => {
    it('zero', () => expect(formatSpeedCompact(0)).toBe('0.00 B/s'));
    it('keeps two decimals below 100', () => expect(formatSpeedCompact(21278)).toBe('20.78 KB/s'));
    it('drops decimals at 100 and above', () => expect(formatSpeedCompact(126976)).toBe('124 KB/s'));
    it('promotes to GB/s', () => expect(formatSpeedCompact(1073741824)).toBe('1.00 GB/s'));
    it('keeps a value that still rounds inside its unit', () => expect(formatSpeedCompact(1048060)).toBe('1023 KB/s'));
    it('does not print a value belonging to the next unit', () => expect(formatSpeedCompact(1048100)).toBe('1.00 MB/s'));
    it('rejects non-finite input', () => expect(formatSpeedCompact(Number.NaN)).toBe('0.00 B/s'));
    it('never exceeds five characters before the unit', () => {
        // The dashboard cell can be as narrow as 72px; anything longer overlaps the other column.
        for (const bytes of [0, 1, 1023, 1024, 999999, 1048575, 1073741823, 1099511627776]) {
            expect(formatSpeedCompact(bytes).split(' ')[0].length).toBeLessThanOrEqual(5);
        }
    });
});

describe('formatDuration', () => {
    it('0ms → 0s', () => expect(formatDuration(0)).toBe('0s'));
    it('500ms → 0s', () => expect(formatDuration(500)).toBe('0s'));
    it('65000ms → 1m 5s', () => expect(formatDuration(65000)).toBe('1m 5s'));
    it('3665000ms → 1h 1m 5s', () => expect(formatDuration(3665000)).toBe('1h 1m 5s'));
    it('86400000ms → 1d 0h 0m 0s', () => expect(formatDuration(86400000)).toBe('1d 0h 0m 0s'));
    it('negative → -1s', () => expect(formatDuration(-1)).toBe('-1s'));
    it('60000ms → 1m 0s', () => expect(formatDuration(60000)).toBe('1m 0s'));
    it('3600000ms → 1h 0m 0s', () => expect(formatDuration(3600000)).toBe('1h 0m 0s'));
    it('5000ms → 5s', () => expect(formatDuration(5000)).toBe('5s'));
    it('125000ms → 2m 5s', () => expect(formatDuration(125000)).toBe('2m 5s'));
});
