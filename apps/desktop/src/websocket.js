// @ts-check
/**
 * @module websocket
 *
 * Traffic stream connection manager using Fetch Stream API.
 *
 * Provides a resilient, auto-reconnecting stream client for real-time
 * traffic data.  Exposes a finite state machine (DISCONNECTED / CONNECTING /
 * CONNECTED / RECONNECTING) so the UI can reflect live connection status.
 *
 * Features:
 *  - Exponential back-off reconnection (base 1 s, max 30 s, 15 attempts)
 *  - Heartbeat detection (30 s silence => dead connection)
 *  - Structured logging via {@link wsLogger}
 */

import { wsLogger as log } from './utils/logger.js';
import { setCoreReachable, isConnectionRefusedError, getApiMode, getTrafficSnapshot, listen } from './api.js';
import { Bus, Events } from './ui/events.js';
import { formatSpeedCompact } from './utils/format.js';
// 直连 addAppMessage(非 showNotification)—— 后者经 state.js→i18n.js,websocket 早期加载会触发
// 循环依赖 TDZ;addAppMessage 仅依赖 api.js,等价效果(入应用日志 + 导航红点)。
import { addAppMessage } from './modules/backend-events.js';

/* ------------------------------------------------------------------ */
/*  Connection state enum                                             */
/* ------------------------------------------------------------------ */

/**
 * Enum-like connection states for UI consumption.
 *
 * @readonly
 * @enum {number}
 */
export const ConnectionState = Object.freeze({
  /** No active connection, not attempting to connect. */
  DISCONNECTED: 0,
  /** A connection attempt is in progress. */
  CONNECTING: 1,
  /** Stream is open and receiving data. */
  CONNECTED: 2,
  /** A previous connection was lost; reconnection is in progress. */
  RECONNECTING: 3,
});

/* ------------------------------------------------------------------ */
/*  Internal shared state                                             */
/* ------------------------------------------------------------------ */

/** @type {{ secret: string }} */
const _wsState = Object.seal({ secret: '' });

/**
 * @type {string} 启动兜底值;正常路径下 `setWsBaseUrl()` 会用实际端口覆盖。
 * ⛔ **不要改回 9090**(CFW 默认端口)——理由同 `api.js` 的 `BASE_URL`.1 订正 J。
 */
let wsBaseUrl = 'ws://127.0.0.1:9099';

/** @type {ConnectionState} */
let _connectionState = ConnectionState.DISCONNECTED;

/** @type {{close: Function, reconnect: Function, isMaxRetriesReached: Function} | null} */
let globalConnectionHandle = null;

/** @type {Function | null} */
let connectionLostCallback = null;

/* ------------------------------------------------------------------ */
/*  Public helpers                                                    */
/* ------------------------------------------------------------------ */

/**
 * Set the secret used for Bearer authentication on the stream endpoint.
 *
 * @param {string} s - Authentication secret
 */
export function setWsSecret(s) {
  _wsState.secret = s || '';
}

/** @alias setWsSecret — kept for backward compatibility with main.js */
export { setWsSecret as setSecret };

/**
 * Set the base URL of the traffic stream server.
 *
 * @param {string} url - WebSocket-style URL (ws:// or wss://);
 *                       the protocol is automatically converted to http(s).
 */
export function setWsBaseUrl(url) {
  wsBaseUrl = url;
}

/** @alias setWsBaseUrl — kept for backward compatibility with main.js */
export { setWsBaseUrl as setBaseUrl };

/**
 * Register a callback invoked when the maximum number of reconnection
 * attempts is exhausted.
 *
 * @param {Function} callback - No-arg notification callback
 */
export function onConnectionLost(callback) {
  connectionLostCallback = callback;
}

/**
 * Programmatically trigger a reconnection attempt.
 * Resets retry counters and aborts the current stream.
 */
export function forceReconnect() {
  if (globalConnectionHandle) {
    globalConnectionHandle.reconnect();
  }
}

/**
 * Check whether the traffic stream is currently connected (or attempting
 * to reconnect and has not yet exhausted retries).
 *
 * @returns {boolean}
 */
export function isTrafficConnected() {
  return (
    globalConnectionHandle !== null &&
    !globalConnectionHandle.isMaxRetriesReached()
  );
}

/**
 * Read-only snapshot of the current connection state.
 *
 * @returns {ConnectionState}
 */
export function getConnectionState() {
  return _connectionState;
}

/* ------------------------------------------------------------------ */
/*  Internal utilities                                                */
/* ------------------------------------------------------------------ */

/**
 * Format a byte-rate into a human-readable speed string.
 *
 * Delegates to the width-bounded formatter: these strings land in the dashboard's 30px
 * Orbitron readout, which has no room for an arbitrarily long number.
 *
 * @param {number} bytes - Bytes per second
 * @returns {string} Formatted speed (e.g. "1.50 MB/s")
 */
function formatSpeed(bytes) {
  return formatSpeedCompact(bytes);
}

/** Sidecar samples are aggregated instead of dropping every record inside the throttle window. */
export const TRAFFIC_BUCKET_MS = 500;

/** @param {unknown} value */
function safeTrafficRate(value) {
  const numeric = Number(value);
  return Number.isFinite(numeric) ? Math.max(0, numeric) : 0;
}

/**
 * Build the backwards-compatible traffic payload consumed by the dashboard.
 * `raw` remains the mean rate; `peak` is additive metadata for transient rendering.
 *
 * @param {unknown} upValue
 * @param {unknown} downValue
 * @param {{peakUp?: unknown, peakDown?: unknown, sampledAt?: number, cadenceMs?: number}} [metadata]
 */
export function buildTrafficSample(upValue, downValue, metadata = {}) {
  const up = safeTrafficRate(upValue);
  const down = safeTrafficRate(downValue);
  const peakUp = Math.max(up, safeTrafficRate(metadata.peakUp));
  const peakDown = Math.max(down, safeTrafficRate(metadata.peakDown));
  const sampledAt = Number.isFinite(metadata.sampledAt) ? Number(metadata.sampledAt) : Date.now();
  const cadenceMs = Math.max(1, Number.isFinite(metadata.cadenceMs)
    ? Number(metadata.cadenceMs)
    : TRAFFIC_BUCKET_MS);

  return {
    up: formatSpeed(up),
    down: formatSpeed(down),
    raw: { up, down },
    peak: { up: peakUp, down: peakDown },
    sampledAt,
    cadenceMs,
  };
}

/**
 * Aggregate all instantaneous sidecar rates inside a fixed time bucket.
 * The timer is owned by the aggregator so close/reconnect can cancel pending delivery.
 *
 * @param {Function} callback
 * @param {{bucketMs?: number, now?: () => number}} [options]
 */
export function createTrafficBucketAggregator(callback, options = {}) {
  const bucketMs = Math.max(50, Number.isFinite(options.bucketMs)
    ? Number(options.bucketMs)
    : TRAFFIC_BUCKET_MS);
  const now = typeof options.now === 'function' ? options.now : Date.now;

  let closed = false;
  /** @type {ReturnType<typeof setTimeout> | null} */
  let timer = null;
  let startedAt = 0;
  let count = 0;
  let upTotal = 0;
  let downTotal = 0;
  let upPeak = 0;
  let downPeak = 0;

  const reset = () => {
    startedAt = 0;
    count = 0;
    upTotal = 0;
    downTotal = 0;
    upPeak = 0;
    downPeak = 0;
  };

  const flush = () => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    if (closed || count === 0) return null;

    const sampledAt = now();
    const sample = buildTrafficSample(upTotal / count, downTotal / count, {
      peakUp: upPeak,
      peakDown: downPeak,
      sampledAt,
      cadenceMs: Math.max(bucketMs, sampledAt - startedAt),
    });
    reset();
    if (typeof callback === 'function') callback(sample);
    return sample;
  };

  const arm = () => {
    if (!timer) timer = setTimeout(flush, bucketMs);
  };

  return {
    /** @param {{up?: unknown, down?: unknown}} raw */
    push(raw) {
      if (closed) return false;
      const up = raw?.up;
      const down = raw?.down;
      if (
        typeof up !== 'number'
        || !Number.isFinite(up)
        || up < 0
        || typeof down !== 'number'
        || !Number.isFinite(down)
        || down < 0
      ) {
        return false;
      }
      if (count === 0) startedAt = now();
      count += 1;
      upTotal += up;
      downTotal += down;
      upPeak = Math.max(upPeak, up);
      downPeak = Math.max(downPeak, down);
      arm();
      return true;
    },
    flush,
    /** @param {{flushPending?: boolean}} [options] */
    close({ flushPending = false } = {}) {
      if (closed) return null;
      const sample = flushPending ? flush() : null;
      closed = true;
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
      reset();
      return sample;
    },
  };
}

/**
 * Transition the global connection state and log the change.
 *
 * @param {ConnectionState} newState
 */
function setState(newState) {
  if (_connectionState === newState) return;
  const labels = Object.entries(ConnectionState)
    .find(([, v]) => v === newState)?.[0] ?? 'UNKNOWN';
  log.info(`state => ${labels}`);
  _connectionState = newState;
  Bus.emit(Events.CONNECTION_STATE_CHANGED, newState);
}

/* ------------------------------------------------------------------ */
/*  connectTrafficService (Path B — /traffic over the core pipe)       */
/* ------------------------------------------------------------------ */

/** ⭐ 后端(托盘速率)推来的累计流量;与 `traffic.rs` 的 `EVT_TRAFFIC_SNAPSHOT` 逐字一致。 */
export const EVT_TRAFFIC_SNAPSHOT = 'traffic-snapshot';
/** 不在控制台页时多久问一次 —— 只为侧栏爪子图标的连接状态(它在每一页都看得见)。 */
export const SERVICE_POLL_BACKGROUND_MS = 5000;

/** 控制台的流量卡片现在显示在屏幕上吗(不在控制台页时它是 display:none)。 */
function trafficCardShown() {
  const canvas = typeof document !== 'undefined' ? document.getElementById('trafficChart') : null;
  return !!canvas && canvas.getClientRects().length > 0;
}

/**
 * Service-mode traffic transport. The core is owned by the SYSTEM service and its
 * controller is a named pipe whose secret the GUI never learns (see
 * `crates/service/src/bin/service.rs`), so there is no fetchable endpoint here:
 * we poll a cumulative snapshot through the authenticated service IPC instead.
 *
 * NOT exported and never selected directly — {@link connectTraffic} owns the choice
 * and re-makes it on every connect attempt. See its doc comment for why.
 *
 * Returns the same handle shape as the sidecar transport.
 *
 * @param {Function} callback - Receives `{ up: string, down: string, raw: Object }`
 * @returns {{ close: Function, reconnect: Function, isMaxRetriesReached: Function }}
 */
function connectTrafficService(callback) {
  const POLL_MS = 1000;
  const MAX_FAILS = 15;
  /** 最近一次收到后端推送的时间;推送新鲜 ⇒ 这一秒不再自己要。 */
  let lastPushAt = 0;
  /** 最近一次真正发出请求的时间(不在控制台时按 5 秒节流)。 */
  let lastAskAt = 0;
  /** 窗口隐藏时停下来了;显示时立刻补一次。 */
  let pausedHidden = false;
  /** @type {null | (() => void)} */
  let unlistenPush = null;

  let isClosed = false;
  let failCount = 0;
  let maxRetriesReached = false;
  /** @type {number|null} */
  let pollTimer = null;
  /** @type {{up:number,down:number,at:number}|null} last cumulative snapshot for diffing */
  let prev = null;

  const stopTimer = () => {
    if (pollTimer) { clearTimeout(pollTimer); pollTimer = null; }
  };

  /**
   * 一份累计快照 → 速率(自己要来的、后端推来的走同一条路)。
   * @param {{up:number,down:number}} snap
   */
  const accept = (snap) => {
    failCount = 0;
    if (_connectionState !== ConnectionState.CONNECTED) {
      setCoreReachable(true);
      setState(ConnectionState.CONNECTED);
    }
    const now = Date.now();
    if (prev) {
      const dt = Math.max(0.25, (now - prev.at) / 1000);
      const up = Math.max(0, snap.up - prev.up) / dt;
      const down = Math.max(0, snap.down - prev.down) / dt;
      if (typeof callback === 'function') {
        callback(buildTrafficSample(up, down, {
          peakUp: up,
          peakDown: down,
          sampledAt: now,
          cadenceMs: dt * 1000,
        }));
      }
    }
    prev = { up: snap.up, down: snap.down, at: now };
  };

  const schedule = () => {
    if (!isClosed) pollTimer = setTimeout(poll, POLL_MS);
  };

  // Poll a cumulative {up,down} snapshot and diff successive samples into per-second
  // rates. B3 exposes GetTrafficSnapshot (not the unbounded /traffic stream); a core
  // restart resets the totals, so a negative diff is clamped to 0.
  // ⭐ 后端推送新鲜 ⇒ 不要;窗口隐藏 ⇒ 停(显示时补);不在控制台 ⇒ 5 秒一次。
  const poll = async () => {
    if (isClosed) return;
    if (typeof document !== 'undefined' && document.hidden) {
      pausedHidden = true;
      return;
    }
    const now = Date.now();
    if (now - lastPushAt < POLL_MS * 1.5) {
      schedule();
      return;
    }
    if (!trafficCardShown() && lastAskAt > 0 && now - lastAskAt < SERVICE_POLL_BACKGROUND_MS) {
      schedule();
      return;
    }
    lastAskAt = now;
    try {
      const snap = await getTrafficSnapshot();
      if (isClosed) return;
      accept(snap);
    } catch (err) {
      failCount++;
      if (failCount === 1 && _connectionState === ConnectionState.CONNECTED) {
        setState(ConnectionState.RECONNECTING);
      }
      if (failCount >= MAX_FAILS && !maxRetriesReached) {
        maxRetriesReached = true;
        setState(ConnectionState.DISCONNECTED);
        // Do NOT claim the core is dead. This branch also fires when the
        // core is alive but reachable over the OTHER transport (a sidecar↔service
        // switch), and the old "Core is not running. Restart core to reconnect."
        // sent the 2026-07-30 investigation down a completely wrong path.
        addAppMessage('warning', 'Traffic monitor lost contact with the core — retrying.');
      } else {
        log.debug('traffic snapshot failed:', err);
      }
    }
    schedule();
  };

  /** 窗口重新显示:停着的话立刻补一次。 */
  const onVisibility = () => {
    if (isClosed || document.hidden || !pausedHidden) return;
    pausedHidden = false;
    stopTimer();
    void poll();
  };
  if (typeof document !== 'undefined') document.addEventListener('visibilitychange', onVisibility);

  // ⭐ 托盘速率开着时后端每秒推一份;收到就当作这一秒的读数,自己不再要。
  void Promise.resolve()
    .then(() => listen(EVT_TRAFFIC_SNAPSHOT, (/** @type {any} */ e) => {
      if (isClosed) return;
      const p = e?.payload;
      if (!p || typeof p.up !== 'number' || typeof p.down !== 'number') return;
      lastPushAt = Date.now();
      accept({ up: p.up, down: p.down });
    }))
    .then((un) => {
      if (isClosed) un?.();
      else unlistenPush = typeof un === 'function' ? un : null;
    })
    .catch(() => { /* 收不到推送就照旧自己要 */ });

  setState(ConnectionState.CONNECTING);
  poll();

  const handle = {
    close() {
      isClosed = true;
      maxRetriesReached = false;
      stopTimer();
      if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', onVisibility);
      unlistenPush?.();
      unlistenPush = null;
      setState(ConnectionState.DISCONNECTED);
    },
    reconnect() {
      if (isClosed) return;
      stopTimer();
      failCount = 0;
      maxRetriesReached = false;
      prev = null;
      lastAskAt = 0;   // 重连要马上问一次,不受「不在控制台 5 秒一次」节流
      setState(ConnectionState.RECONNECTING);
      poll();
    },
    isMaxRetriesReached() {
      return maxRetriesReached;
    },
  };

  // `globalConnectionHandle` belongs to the supervisor alone. An inner
  // transport must never claim it, or the supervisor's own handle (the one
  // `forceReconnect()` / `isTrafficConnected()` reach) gets shadowed.
  return handle;
}

/* ------------------------------------------------------------------ */
/*  connectTrafficSidecar (the GUI-spawned core over HTTP)             */
/* ------------------------------------------------------------------ */

/**
 * Sidecar traffic transport: a persistent `/traffic` stream over the core's TCP
 * controller, using the Fetch ReadableStream API (not WebSocket). Reconnects with
 * exponential back-off; a 30-second heartbeat treats a silent connection as dead.
 *
 * NOT exported and never selected directly — {@link connectTraffic} owns the choice
 * and re-makes it on every connect attempt. See its doc comment for why.
 *
 * @param {Function} callback - Receives `{ up: string, down: string, raw: Object }`
 * @returns {{ close: Function, reconnect: Function, isMaxRetriesReached: Function }}
 */
function connectTrafficSidecar(callback) {
  /** @type {AbortController} */
  let abortController = new AbortController();

  /** @type {number | null} */
  let retryTimer = null;

  /** @type {number} */
  let retryCount = 0;

  /** @type {boolean} */
  let isClosed = false;

  /** @type {boolean} */
  let maxRetriesReached = false;

  /** @type {number} Monotonic token used to ignore callbacks from superseded streams. */
  let connectionGeneration = 0;

  /** @type {boolean} Whether the last error was a connection-refused (core not running) */
  let isConnectionRefused = false;

  /* ---- constants ---- */
  const MAX_RETRIES = 15;
  const MAX_RETRIES_REFUSED = 3; // 内核未运行时最多重试 3 次
  const BASE_DELAY = 1000;
  const MAX_DELAY = 30000;
  const HEARTBEAT_TIMEOUT = 30_000; // 30 s

  /* ---- heartbeat timer ---- */
  /** @type {number|null} */
  let heartbeatTimer = null;

  /** @type {ReturnType<typeof createTrafficBucketAggregator> | null} */
  let activeTrafficAggregator = null;

  /**
   * Close only the aggregator owned by an attempt; a stale attempt must never close
   * the aggregator installed by a newer connection generation.
   * @param {ReturnType<typeof createTrafficBucketAggregator> | null} [aggregator]
   * @param {boolean} [flushPending=false]
   */
  const closeTrafficAggregator = (
    aggregator = activeTrafficAggregator,
    flushPending = false,
  ) => {
    if (!aggregator) return;
    aggregator.close({ flushPending });
    if (activeTrafficAggregator === aggregator) activeTrafficAggregator = null;
  };

  /** Reset the heartbeat countdown for the active connection generation. */
  const touchHeartbeat = (/** @type {number} */ generation, /** @type {AbortController} */ controller) => {
    if (generation !== connectionGeneration || isClosed) return;
    if (heartbeatTimer) clearTimeout(heartbeatTimer);
    heartbeatTimer = setTimeout(() => {
      if (generation !== connectionGeneration || isClosed) return;
      log.warn('heartbeat timeout — no data for 30 s, reconnecting');
      controller.abort(); // triggers catch => handleClose
    }, HEARTBEAT_TIMEOUT);
  };

  /** Stop the heartbeat timer. */
  const stopHeartbeat = () => {
    if (heartbeatTimer) {
      clearTimeout(heartbeatTimer);
      heartbeatTimer = null;
    }
  };

  /* ---------------------------------------------------------------- */

  /**
   * Core connection routine.
   * @private
   */
  const connect = async () => {
    if (retryTimer) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
    if (isClosed) return;

    const generation = ++connectionGeneration;
    stopHeartbeat();
    closeTrafficAggregator();

    setState(
      retryCount > 0
        ? ConnectionState.RECONNECTING
        : ConnectionState.CONNECTING,
    );

    // Convert ws(s) to http(s) for the Fetch API
    const httpUrl = wsBaseUrl
      .replace('ws://', 'http://')
      .replace('wss://', 'https://');
    const streamUrl = `${httpUrl}/traffic`;

    const controller = new AbortController();
    abortController = controller;
    const trafficAggregator = createTrafficBucketAggregator(callback);
    activeTrafficAggregator = trafficAggregator;

    try {
      /** @type {HeadersInit} */
      const headers = {};
      if (_wsState.secret) {
        headers['Authorization'] = `Bearer ${_wsState.secret}`;
      }

      log.debug(`fetching ${streamUrl} ...`);

      const response = await fetch(streamUrl, {
        headers,
        signal: controller.signal,
      });

      if (generation !== connectionGeneration || isClosed) {
        closeTrafficAggregator(trafficAggregator);
        return;
      }
      if (!response.ok) {
        throw new Error(`HTTP ${response.status}`);
      }

      // --- stream established ---
      retryCount = 0;
      maxRetriesReached = false;
      isConnectionRefused = false;
      setState(ConnectionState.CONNECTED);
      touchHeartbeat(generation, controller);

      if (!response.body) throw new Error('Response body is null');
      const reader = response.body.getReader();
      const decoder = new TextDecoder();

      /** @type {string} */
      let buffer = '';
      let parseErrorCount = 0;

      /**
       * Process a single JSON line from the traffic stream.
       * @param {string} trimmed
       */
      function processLine(trimmed) {
        const data = JSON.parse(trimmed);
        if (!trafficAggregator.push(data)) {
          throw new Error('Invalid traffic sample');
        }
        parseErrorCount = 0;
      }

      while (true) {
        const { done, value } = await reader.read();
        if (done) break;

        touchHeartbeat(generation, controller); // any data counts as a heartbeat

        buffer += decoder.decode(value, { stream: true });
        const lines = buffer.split('\n');
        buffer = /** @type {string} */ (lines.pop()); // keep incomplete tail

        for (const line of lines) {
          const trimmed = line.trim();
          if (!trimmed) continue;

          try {
            processLine(trimmed);
          } catch {
            parseErrorCount++;
            if (parseErrorCount > 10) {
              log.error('too many parse errors — reconnecting');
              throw new Error('Too many parse errors');
            }
          }
        }
      }

      // Stream ended gracefully; preserve a final partial bucket before retrying.
      handleClose(generation, trafficAggregator, true);
    } catch (err) {
      const error = /** @type {Error} */ (err);
      if (error.name === 'AbortError') {
        if (generation !== connectionGeneration || isClosed) {
          closeTrafficAggregator(trafficAggregator);
          return;
        }
        // Heartbeat timeout on the active generation — treat as disconnection.
        handleClose(generation, trafficAggregator);
        return;
      }
      if (generation !== connectionGeneration || isClosed) {
        closeTrafficAggregator(trafficAggregator);
        return;
      }

      // 检测连接被拒绝（内核未运行）
      isConnectionRefused = isConnectionRefusedError(error);

      if (isConnectionRefused) {
        setCoreReachable(false);
        // 连接被拒绝时降级日志：首次 warn，后续 debug
        if (retryCount === 0) {
          log.warn('stream error: core unreachable');
        } else {
          log.debug(`stream error: core unreachable (retry #${retryCount})`);
        }
      } else {
        log.error('stream error:', error.message || error);
      }
      handleClose(generation, trafficAggregator, true);
    }
  };

  /**
   * Handle disconnection — schedule retry or notify permanent failure.
   * @param {number} generation
   * @param {ReturnType<typeof createTrafficBucketAggregator>} trafficAggregator
   * @param {boolean} [flushPending=false]
   * @private
   */
  function handleClose(generation, trafficAggregator, flushPending = false) {
    closeTrafficAggregator(trafficAggregator, flushPending);
    if (generation !== connectionGeneration || isClosed) return;
    stopHeartbeat();

    // Retrying NEVER terminates. The old code stopped after
    // MAX_RETRIES_REFUSED (3) whenever the core looked unreachable — but "the core is
    // restarting" presents exactly as unreachable, so a normal transient was treated as
    // a terminal state and only an explicit CORE_RESTARTED could ever revive the stream.
    // CVR retries every 1 s forever (use-mihomo-ws-subscription.ts); we do the same with
    // a capped exponential back-off. `maxRetriesReached` survives as a DISPLAY flag only
    // (it gates the one-shot user notification and `isTrafficConnected()`), never as a
    // stop condition. Do not reintroduce a give-up branch here.
    retryCount++;
    const delay = Math.min(MAX_DELAY, BASE_DELAY * Math.pow(2, retryCount - 1));
    const noticeThreshold = isConnectionRefused ? MAX_RETRIES_REFUSED : MAX_RETRIES;

    if (isConnectionRefused) {
      log.debug(`reconnect #${retryCount} in ${delay} ms (core unreachable)`);
    } else {
      log.warn(`reconnect #${retryCount} in ${delay} ms`);
    }

    if (retryCount >= noticeThreshold && !maxRetriesReached) {
      // Down long enough to be worth telling the user about — once. Keep retrying.
      maxRetriesReached = true;
      setState(ConnectionState.DISCONNECTED);

      // User-facing notification —— 走统一管道(入应用日志 + 导航红点);
      // 原 (window).showNotification 从未挂载,是静默死代码(F4)。addAppMessage(type, message)。
      // Never assert the core is dead — this also fires when the core is
      // alive on the other transport, and the old wording actively misled diagnosis.
      addAppMessage('warning', 'Traffic monitor lost contact with the core — retrying.');

      if (typeof connectionLostCallback === 'function') {
        connectionLostCallback();
      }
    } else if (!maxRetriesReached) {
      setState(ConnectionState.RECONNECTING);
    }

    retryTimer = setTimeout(connect, delay);
  }

  /* ---- kick off ---- */
  connect();

  /* ---- handle object ---- */
  const handle = {
    /**
     * Permanently close the connection and release resources.
     */
    close() {
      isClosed = true;
      connectionGeneration += 1;
      maxRetriesReached = false;
      stopHeartbeat();
      closeTrafficAggregator();
      if (retryTimer) {
        clearTimeout(retryTimer);
        retryTimer = null;
      }
      abortController.abort();
      setState(ConnectionState.DISCONNECTED);
    },

    /**
     * Force an immediate reconnection (resets retry counters).
     */
    reconnect() {
      connectionGeneration += 1;
      if (retryTimer) {
        clearTimeout(retryTimer);
        retryTimer = null;
      }
      stopHeartbeat();
      closeTrafficAggregator();
      maxRetriesReached = false;
      retryCount = 0;
      isConnectionRefused = false;
      abortController.abort();
      connect();
    },

    /**
     * @returns {boolean} Whether the max retry limit has been reached.
     */
    isMaxRetriesReached() {
      return maxRetriesReached;
    },
  };

  // The supervisor owns `globalConnectionHandle`; see connectTrafficService.
  return handle;
}

/* ------------------------------------------------------------------ */
/*  connectTraffic (supervisor — owns WHICH transport, and re-decides) */
/* ------------------------------------------------------------------ */

/**
 * Open the traffic stream and feed formatted samples to `callback`.
 *
 * This is a **supervisor**: it implements no transport itself. It holds one inner
 * transport and **re-selects it from `getApiMode()` on every connect attempt**.
 *
 * ⚠ The re-selection is the whole point of this function — do not inline the branch
 * back into a one-shot `if` at construction time.
 *
 * Why: the core is reachable two structurally different ways, and which one
 * is correct changes at RUNTIME (enabling TUN on Windows hands the core to the SYSTEM
 * service; disabling it hands the core back to a GUI-spawned sidecar). The two are not
 * interchangeable — the service core has no TCP controller (port sentinel 0, empty
 * secret; `ui/tun.js`) and its pipe secret is deliberately withheld from the GUI
 * (`crates/service/src/bin/service.rs`), while `getTrafficSnapshot` only exists on the
 * service IPC. Binding the transport once, at construction, meant a mode switch left
 * the stream talking to something that no longer existed — in BOTH directions. The
 * 2026-07-30 field report showed the paw icon greying out, rates frozen at 0.00 and the
 * chart flatlining, all three being one dead transport.
 *
 * Note this deliberately does NOT key off `Events.CORE_RESTARTED`: `setApiMode` has
 * three call sites and only a convention (not a guarantee) that each one emits. Reading
 * the mode at connect time makes a missed event self-healing on the next attempt.
 *
 * @param {Function} callback - Receives `{ up: string, down: string, raw: Object }`
 * @returns {{ close: Function, reconnect: Function, isMaxRetriesReached: Function }}
 */
export function connectTraffic(callback) {
  // Close any existing connection to prevent resource leaks
  if (globalConnectionHandle) {
    globalConnectionHandle.close();
    globalConnectionHandle = null;
  }

  let isClosed = false;
  /** @type {{close: Function, reconnect: Function, isMaxRetriesReached: Function} | null} */
  let inner = null;

  const openInner = () => {
    if (isClosed) return;
    if (inner) {
      inner.close();
      inner = null;
    }
    inner =
      getApiMode() === 'service'
        ? connectTrafficService(callback)
        : connectTrafficSidecar(callback);
  };

  const handle = {
    /** Permanently close the stream and release the inner transport. */
    close() {
      isClosed = true;
      if (inner) {
        inner.close();
        inner = null;
      }
      if (globalConnectionHandle === handle) {
        globalConnectionHandle = null;
      }
    },

    /**
     * Reconnect — and re-decide the transport. Callers use this after a core restart,
     * which is exactly when the api mode may have flipped.
     */
    reconnect() {
      if (isClosed) return;
      openInner();
    },

    /** @returns {boolean} Whether the inner transport has been down long enough to report. */
    isMaxRetriesReached() {
      return inner ? inner.isMaxRetriesReached() : false;
    },
  };

  openInner();
  globalConnectionHandle = handle;
  return handle;
}
