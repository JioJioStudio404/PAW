import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
    ConnectionState,
    TRAFFIC_BUCKET_MS,
    buildTrafficSample,
    createTrafficBucketAggregator,
    setWsSecret,
    setWsBaseUrl,
    onConnectionLost,
    forceReconnect,
    isTrafficConnected,
    getConnectionState,
    connectTraffic,
} from './websocket.js';
import { setApiMode } from './api.js';

// ═══════════════════════════════════════════════════════════════════════════════
//  ConnectionState enum
// ═══════════════════════════════════════════════════════════════════════════════

describe('ConnectionState', () => {
    it('has correct values', () => {
        expect(ConnectionState.DISCONNECTED).toBe(0);
        expect(ConnectionState.CONNECTING).toBe(1);
        expect(ConnectionState.CONNECTED).toBe(2);
        expect(ConnectionState.RECONNECTING).toBe(3);
    });

    it('is frozen', () => {
        expect(Object.isFrozen(ConnectionState)).toBe(true);
    });

    it('has exactly 4 states', () => {
        expect(Object.keys(ConnectionState)).toHaveLength(4);
    });

    it('values are sequential integers', () => {
        const values = Object.values(ConnectionState).sort((a, b) => a - b);
        expect(values).toEqual([0, 1, 2, 3]);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  setWsSecret
// ═══════════════════════════════════════════════════════════════════════════════

describe('setWsSecret', () => {
    it('sets secret without error', () => {
        expect(() => setWsSecret('test-secret')).not.toThrow();
    });

    it('handles empty string', () => {
        expect(() => setWsSecret('')).not.toThrow();
    });

    it('handles falsy values', () => {
        expect(() => setWsSecret(/** @type {any} */ (null))).not.toThrow();
        expect(() => setWsSecret(/** @type {any} */ (undefined))).not.toThrow();
    });

    it('is a function', () => {
        expect(typeof setWsSecret).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  setWsBaseUrl
// ═══════════════════════════════════════════════════════════════════════════════

describe('setWsBaseUrl', () => {
    it('sets URL without error', () => {
        expect(() => setWsBaseUrl('ws://127.0.0.1:9090')).not.toThrow();
    });

    it('handles wss:// URLs', () => {
        expect(() => setWsBaseUrl('wss://example.com:9090')).not.toThrow();
    });

    it('is a function', () => {
        expect(typeof setWsBaseUrl).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  onConnectionLost
// ═══════════════════════════════════════════════════════════════════════════════

describe('onConnectionLost', () => {
    it('accepts a callback without error', () => {
        expect(() => onConnectionLost(() => {})).not.toThrow();
    });

    it('accepts null without error', () => {
        expect(() => onConnectionLost(/** @type {any} */ (null))).not.toThrow();
    });

    it('is a function', () => {
        expect(typeof onConnectionLost).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  getConnectionState
// ═══════════════════════════════════════════════════════════════════════════════

describe('getConnectionState', () => {
    it('returns DISCONNECTED initially', () => {
        expect(getConnectionState()).toBe(ConnectionState.DISCONNECTED);
    });

    it('returns a ConnectionState value', () => {
        const state = getConnectionState();
        expect(Object.values(ConnectionState)).toContain(state);
    });

    it('is a function', () => {
        expect(typeof getConnectionState).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  isTrafficConnected
// ═══════════════════════════════════════════════════════════════════════════════

describe('isTrafficConnected', () => {
    it('returns false when no connection handle exists', () => {
        expect(isTrafficConnected()).toBe(false);
    });

    it('returns a boolean', () => {
        expect(typeof isTrafficConnected()).toBe('boolean');
    });

    it('is a function', () => {
        expect(typeof isTrafficConnected).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  forceReconnect
// ═══════════════════════════════════════════════════════════════════════════════

describe('forceReconnect', () => {
    it('does not throw when no connection handle exists', () => {
        expect(() => forceReconnect()).not.toThrow();
    });

    it('is a function', () => {
        expect(typeof forceReconnect).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  connectTraffic
// ═══════════════════════════════════════════════════════════════════════════════

describe('connectTraffic', () => {
    /** @type {any} */
    let handle;

    beforeEach(() => {
        vi.stubGlobal('fetch', vi.fn((/** @type {any} */ _url, /** @type {any} */ options = {}) => (
            new Promise((_resolve, reject) => {
                const rejectAbort = () => {
                    const error = new Error('aborted');
                    error.name = 'AbortError';
                    reject(error);
                };
                if (options.signal?.aborted) rejectAbort();
                else options.signal?.addEventListener('abort', rejectAbort, { once: true });
            })
        )));
    });

    afterEach(async () => {
        if (handle) {
            handle.close();
            handle = null;
        }
        await Promise.resolve();
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('returns a handle object', () => {
        handle = connectTraffic(() => {});
        expect(handle).toBeDefined();
        expect(typeof handle).toBe('object');
    });

    it('handle has close method', () => {
        handle = connectTraffic(() => {});
        expect(typeof handle.close).toBe('function');
    });

    it('handle has reconnect method', () => {
        handle = connectTraffic(() => {});
        expect(typeof handle.reconnect).toBe('function');
    });

    it('handle has isMaxRetriesReached method', () => {
        handle = connectTraffic(() => {});
        expect(typeof handle.isMaxRetriesReached).toBe('function');
    });

    it('close can be called without error', () => {
        handle = connectTraffic(() => {});
        expect(() => handle.close()).not.toThrow();
    });

    it('isMaxRetriesReached returns false initially', () => {
        handle = connectTraffic(() => {});
        expect(handle.isMaxRetriesReached()).toBe(false);
    });

    it('after close, isTrafficConnected returns false', () => {
        handle = connectTraffic(() => {});
        handle.close();
        expect(isTrafficConnected()).toBe(false);
    });

    it('ignores the aborted generation after an immediate force reconnect', async () => {
        vi.useFakeTimers();
        handle = connectTraffic(() => {});
        expect(fetch).toHaveBeenCalledTimes(1);

        handle.reconnect();
        expect(fetch).toHaveBeenCalledTimes(2);
        await Promise.resolve();
        await Promise.resolve();

        await vi.advanceTimersByTimeAsync(2000);
        expect(fetch).toHaveBeenCalledTimes(2);
    });

    it('is a function', () => {
        expect(typeof connectTraffic).toBe('function');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  Transport re-selection (the supervisor invariant)
//
//  connectTraffic must re-read the api mode on EVERY connect attempt, not bind the
//  transport once at construction. Enabling/disabling TUN on Windows moves the core
//  between a GUI sidecar (HTTP) and the SYSTEM service (IPC poll) at runtime, and the
//  two are not interchangeable — a handle stuck on the wrong one talks to something
//  that no longer exists, which is what killed the traffic UI in the field.
//
//  Observable: only the sidecar transport touches `fetch`. The service transport goes
//  through the Tauri service IPC and must leave `fetch` untouched.
// ═══════════════════════════════════════════════════════════════════════════════

describe('connectTraffic transport re-selection', () => {
    /** @type {any} */
    let handle;

    beforeEach(() => {
        vi.stubGlobal('fetch', vi.fn((/** @type {any} */ _url, /** @type {any} */ options = {}) => (
            new Promise((_resolve, reject) => {
                const rejectAbort = () => {
                    const error = new Error('aborted');
                    error.name = 'AbortError';
                    reject(error);
                };
                if (options.signal?.aborted) rejectAbort();
                else options.signal?.addEventListener('abort', rejectAbort, { once: true });
            })
        )));
    });

    afterEach(async () => {
        if (handle) {
            handle.close();
            handle = null;
        }
        setApiMode('sidecar');   // never leak the mode into another test
        await Promise.resolve();
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('switches sidecar → service on reconnect (TUN turned ON at runtime)', () => {
        setApiMode('sidecar');
        handle = connectTraffic(() => {});
        expect(fetch).toHaveBeenCalledTimes(1);       // sidecar transport is live

        setApiMode('service');
        handle.reconnect();

        // Service transport must not reach for fetch. A handle that bound its transport
        // at construction would issue a second fetch here — against a port the SYSTEM
        // core does not listen on (port sentinel 0, empty secret).
        expect(fetch).toHaveBeenCalledTimes(1);
    });

    it('switches service → sidecar on reconnect (TUN turned OFF at runtime)', () => {
        setApiMode('service');
        handle = connectTraffic(() => {});
        expect(fetch).not.toHaveBeenCalled();         // service transport is live

        setApiMode('sidecar');
        handle.reconnect();

        // The symmetric direction: a construction-bound handle would keep polling
        // GetTrafficSnapshot, which only exists on the service IPC.
        expect(fetch).toHaveBeenCalledTimes(1);
    });

    it('keeps the same transport when the mode did not change', () => {
        setApiMode('sidecar');
        handle = connectTraffic(() => {});
        handle.reconnect();
        expect(fetch).toHaveBeenCalledTimes(2);       // reconnect still reconnects
    });

    it('close() releases the inner transport and clears the global handle', () => {
        setApiMode('service');
        handle = connectTraffic(() => {});
        expect(isTrafficConnected()).toBe(true);
        handle.close();
        expect(isTrafficConnected()).toBe(false);
        handle = null;
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  Module exports
// ═══════════════════════════════════════════════════════════════════════════════

describe('websocket exports', () => {
    it('exports ConnectionState as frozen object', () => {
        expect(ConnectionState).toBeDefined();
        expect(Object.isFrozen(ConnectionState)).toBe(true);
    });

    it('exports setWsSecret', () => {
        expect(typeof setWsSecret).toBe('function');
    });

    it('exports setWsBaseUrl', () => {
        expect(typeof setWsBaseUrl).toBe('function');
    });

    it('exports onConnectionLost', () => {
        expect(typeof onConnectionLost).toBe('function');
    });

    it('exports forceReconnect', () => {
        expect(typeof forceReconnect).toBe('function');
    });

    it('exports isTrafficConnected', () => {
        expect(typeof isTrafficConnected).toBe('function');
    });

    it('exports getConnectionState', () => {
        expect(typeof getConnectionState).toBe('function');
    });

    it('exports connectTraffic', () => {
        expect(typeof connectTraffic).toBe('function');
    });
});


describe('traffic sample metadata', () => {
    it('keeps the legacy payload while carrying peak, cadence and timestamp', () => {
        const sample = buildTrafficSample(1536, 2048, {
            peakUp: 4096,
            peakDown: 8192,
            sampledAt: 12_345,
            cadenceMs: 750,
        });

        expect(sample.up).toBe('1.50 KB/s');
        expect(sample.down).toBe('2.00 KB/s');
        expect(sample.raw).toEqual({ up: 1536, down: 2048 });
        expect(sample.peak).toEqual({ up: 4096, down: 8192 });
        expect(sample.sampledAt).toBe(12_345);
        expect(sample.cadenceMs).toBe(750);
    });

    it('sanitizes invalid rates and never reports a peak below the mean', () => {
        const sample = buildTrafficSample(-1, Number.NaN, {
            peakUp: -10,
            peakDown: 0,
        });

        expect(sample.raw).toEqual({ up: 0, down: 0 });
        expect(sample.peak).toEqual({ up: 0, down: 0 });
        expect(sample.up).toBe('0.00 B/s');
        expect(sample.down).toBe('0.00 B/s');
    });
});

describe('sidecar traffic bucket aggregation', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        vi.setSystemTime(1000);
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('aggregates every sample into mean values and preserves burst peaks', () => {
        const callback = vi.fn();
        const aggregator = createTrafficBucketAggregator(callback);

        aggregator.push({ up: 100, down: 200 });
        vi.advanceTimersByTime(100);
        aggregator.push({ up: 900, down: 400 });
        vi.advanceTimersByTime(TRAFFIC_BUCKET_MS - 100);

        expect(callback).toHaveBeenCalledTimes(1);
        expect(callback).toHaveBeenCalledWith(expect.objectContaining({
            raw: { up: 500, down: 300 },
            peak: { up: 900, down: 400 },
            cadenceMs: TRAFFIC_BUCKET_MS,
        }));
        aggregator.close();
    });

    it('supports deterministic manual flush without waiting for the timer', () => {
        const callback = vi.fn();
        const aggregator = createTrafficBucketAggregator(callback, { bucketMs: 1000 });
        aggregator.push({ up: 300, down: 600 });
        vi.advanceTimersByTime(250);

        const sample = aggregator.flush();

        expect(sample?.raw).toEqual({ up: 300, down: 600 });
        expect(sample?.peak).toEqual({ up: 300, down: 600 });
        expect(sample?.cadenceMs).toBe(1000);
        expect(callback).toHaveBeenCalledTimes(1);
        expect(vi.getTimerCount()).toBe(0);
        aggregator.close();
    });

    it('flushes a partial bucket exactly once when a live stream ends', () => {
        const callback = vi.fn();
        const aggregator = createTrafficBucketAggregator(callback);
        aggregator.push({ up: 1200, down: 2400 });
        vi.advanceTimersByTime(125);

        const sample = aggregator.close({ flushPending: true });
        vi.advanceTimersByTime(TRAFFIC_BUCKET_MS);

        expect(sample?.raw).toEqual({ up: 1200, down: 2400 });
        expect(sample?.peak).toEqual({ up: 1200, down: 2400 });
        expect(callback).toHaveBeenCalledTimes(1);
        expect(vi.getTimerCount()).toBe(0);
    });

    it('skips malformed records instead of diluting valid bucket means', () => {
        const callback = vi.fn();
        const aggregator = createTrafficBucketAggregator(callback);

        expect(aggregator.push({ up: 'invalid', down: 9999 })).toBe(false);
        expect(aggregator.push({ up: null, down: 9999 })).toBe(false);
        expect(aggregator.push({ up: false, down: 9999 })).toBe(false);
        expect(aggregator.push({ up: '', down: 9999 })).toBe(false);
        expect(aggregator.push({ up: 9999, down: null })).toBe(false);
        expect(aggregator.push({ up: 200, down: 400 })).toBe(true);
        vi.advanceTimersByTime(TRAFFIC_BUCKET_MS);

        expect(callback).toHaveBeenCalledWith(expect.objectContaining({
            raw: { up: 200, down: 400 },
            peak: { up: 200, down: 400 },
        }));
        aggregator.close();
    });

    it('cancels pending delivery on explicit close and ignores later samples', () => {
        const callback = vi.fn();
        const aggregator = createTrafficBucketAggregator(callback);
        aggregator.push({ up: 1000, down: 2000 });

        aggregator.close();
        aggregator.push({ up: 9000, down: 9000 });
        vi.advanceTimersByTime(TRAFFIC_BUCKET_MS * 2);

        expect(callback).not.toHaveBeenCalled();
        expect(vi.getTimerCount()).toBe(0);
    });
});
