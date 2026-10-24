// @ts-check
/**
 * Explicit visual harness for the dashboard traffic animation — now the liquid wave
 * (earlier: the 3.0 equalizer). Loaded only when the window URL contains `?traffic-demo=1`.
 *
 * The harness pushes INSTANTANEOUS rates at `SAMPLE_MS` into the SAME
 * `createTrafficBucketAggregator` the sidecar stream uses, so the review exercises the real
 * 500ms mean/max bucketing rather than a hand-made payload. The shared scale (which drives
 * both waves' amplitude) can only be judged when both channels are fed from one aggregated sample.
 *
 * Stage list is ordered to walk every visual state once per cycle:
 *   idle → download → upload → dual(10:1) → burst → gap(stale) → return-idle
 */
import { createTrafficBucketAggregator, TRAFFIC_BUCKET_MS } from '../websocket.js';

/** @typedef {(data: any) => void} TrafficCallback */
/**
 * @typedef {{
 *   name: string,
 *   durationMs: number,
 *   silent?: boolean,
 *   sample: (progress: number, elapsedMs: number) => { up: number, down: number },
 * }} DemoStage
 */

/** Instantaneous push cadence. Several land in each 500ms bucket → mean and max differ. */
const SAMPLE_MS = 60;
const KIB = 1024;
const MIB = 1024 * KIB;

/** @param {number} value */
function clamp01(value) {
  return Math.min(1, Math.max(0, Number.isFinite(value) ? value : 0));
}

/** @param {number} edge0 @param {number} edge1 @param {number} value */
function smoothstep(edge0, edge1, value) {
  const amount = clamp01((value - edge0) / Math.max(0.0001, edge1 - edge0));
  return amount * amount * (3 - (2 * amount));
}

/** Make active stages enter and leave without a discontinuous target jump. @param {number} progress */
function stageEnvelope(progress) {
  return smoothstep(0, 0.12, progress) * (1 - smoothstep(0.86, 1, progress));
}

/**
 * Short, sharp transient riding on the baseline. Its duty cycle is deliberately far below the
 * bucket width so a spike raises the bucket max well above its mean → visible peak cap.
 * @param {number} elapsedMs @param {number} periodMs @param {number} widthMs
 */
function spike(elapsedMs, periodMs, widthMs) {
  const phase = elapsedMs % periodMs;
  if (phase > widthMs) return 0;
  return Math.sin((phase / widthMs) * Math.PI);
}

/** @type {DemoStage[]} */
const STAGES = [
  {
    // Zero rates on an open stream: bars fall to nothing and the centre baseline is the only
    // thing left on the card. This stage exists to review that resting frame.
    name: 'idle',
    durationMs: 5000,
    sample: () => ({ up: 0, down: 0 }),
  },
  {
    name: 'download',
    durationMs: 9000,
    sample: (progress, elapsedMs) => {
      const envelope = stageEnvelope(progress);
      const wave = 0.58 + (0.28 * Math.sin(elapsedMs / 420)) + (0.14 * Math.sin(elapsedMs / 137));
      const transient = spike(elapsedMs, 1500, 140) * 3.2 * MIB;
      return {
        up: envelope * (28 * KIB),
        down: envelope * (((1.4 + (5.8 * Math.max(0.08, wave))) * MIB) + transient),
      };
    },
  },
  {
    name: 'upload',
    durationMs: 9000,
    sample: (progress, elapsedMs) => {
      const envelope = stageEnvelope(progress);
      const wave = 0.6 + (0.25 * Math.sin(elapsedMs / 360)) + (0.15 * Math.cos(elapsedMs / 171));
      const transient = spike(elapsedMs, 1700, 120) * 2.1 * MIB;
      return {
        up: envelope * (((0.8 + (3.6 * Math.max(0.08, wave))) * MIB) + transient),
        down: envelope * (72 * KIB),
      };
    },
  },
  {
    // Down is held at ~10x up: the shared-scale acceptance gate is that these
    // must NOT render at similar heights the way per-channel auto-scaling did.
    name: 'dual-10x',
    durationMs: 10_000,
    sample: (progress, elapsedMs) => {
      const envelope = stageEnvelope(progress);
      const downWave = 0.62 + (0.25 * Math.sin(elapsedMs / 310)) + (0.13 * Math.cos(elapsedMs / 97));
      const base = 0.62 + (0.3 * Math.cos(elapsedMs / 390));
      const up = envelope * Math.max(0.08, base) * (620 * KIB);
      return {
        up,
        down: envelope * Math.max(0.08, downWave) * (6.2 * MIB),
      };
    },
  },
  {
    // Low mean + hard periodic transients: isolates "does a 500ms burst survive the 12s
    // window and show up as a cap" from ordinary wave motion.
    name: 'burst',
    durationMs: 6000,
    sample: (progress, elapsedMs) => {
      const envelope = stageEnvelope(progress);
      const baseline = 240 * KIB;
      return {
        up: envelope * (baseline * 0.4),
        down: envelope * (baseline + (spike(elapsedMs, 1200, 90) * 8 * MIB)),
      };
    },
  },
  {
    // Emit nothing at all. Cadence-aware stale fires at max(2500ms, 2.5x cadence) and freezes
    // the history at reduced brightness, baseline included; the next sample restores full
    // brightness. Compare this dimmed line against `idle` above — telling those two apart is
    // the whole reason the baseline carries a per-state opacity.
    name: 'gap-stale',
    durationMs: 5000,
    silent: true,
    sample: () => ({ up: 0, down: 0 }),
  },
  {
    name: 'return-idle',
    durationMs: 5000,
    sample: () => ({ up: 0, down: 0 }),
  },
];

const CYCLE_MS = STAGES.reduce((total, stage) => total + stage.durationMs, 0);

/** @param {number} cycleElapsed */
function resolveStage(cycleElapsed) {
  let offset = 0;
  for (let index = 0; index < STAGES.length; index++) {
    const stage = STAGES[index];
    if (cycleElapsed < offset + stage.durationMs) {
      return { stage, index, elapsedMs: cycleElapsed - offset };
    }
    offset += stage.durationMs;
  }
  return { stage: STAGES[0], index: 0, elapsedMs: 0 };
}

/**
 * Start the visual traffic sequence and return the same handle shape as connectTraffic().
 * @param {TrafficCallback} callback
 * @returns {{ close: () => void, reconnect: () => void, isMaxRetriesReached: () => boolean }}
 */
export function startTrafficDemo(callback) {
  let closed = false;
  let startedAt = performance.now();
  let lastStageIndex = -1;
  /** @type {ReturnType<typeof setTimeout> | null} */
  let timer = null;
  /** @type {ReturnType<typeof createTrafficBucketAggregator>} */
  let aggregator = createTrafficBucketAggregator(callback, { bucketMs: TRAFFIC_BUCKET_MS });

  const clearTimer = () => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
  };

  const setStageMarker = (/** @type {string|null} */ name) => {
    const chart = document.getElementById('trafficChart');
    if (!chart) return;
    if (name) chart.dataset.demoStage = name;
    else delete chart.dataset.demoStage;
  };

  const tick = () => {
    if (closed) return;
    const now = performance.now();
    const cycleElapsed = (now - startedAt) % CYCLE_MS;
    const { stage, index, elapsedMs } = resolveStage(cycleElapsed);
    const progress = clamp01(elapsedMs / stage.durationMs);

    if (index !== lastStageIndex) {
      lastStageIndex = index;
      setStageMarker(stage.name);
    }

    // A silent stage must not deliver a zero sample: "no data arriving" is what produces the
    // stale state, whereas a zero rate is an ordinary idle sample.
    if (!stage.silent) {
      const rates = stage.sample(progress, elapsedMs);
      aggregator.push({ up: rates.up, down: rates.down });
    }
    timer = setTimeout(tick, SAMPLE_MS);
  };

  tick();

  return {
    close() {
      closed = true;
      clearTimer();
      aggregator.close();
      setStageMarker(null);
    },
    reconnect() {
      clearTimer();
      aggregator.close();
      aggregator = createTrafficBucketAggregator(callback, { bucketMs: TRAFFIC_BUCKET_MS });
      closed = false;
      startedAt = performance.now();
      lastStageIndex = -1;
      tick();
    },
    isMaxRetriesReached() {
      return false;
    },
  };
}
