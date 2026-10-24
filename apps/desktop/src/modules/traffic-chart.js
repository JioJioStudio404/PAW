// @ts-check
/**
 * @module traffic-chart
 *
 * ⭐ 控制台流量动画 = **液态光波**。
 *
 * 上传在中线上方(蓝)、下载在下方(绿);每个方向 3 层、每层 5 个游动的波峰,**振幅 = 当前速率**,
 * 波峰游动与起伏随速率加快,空闲时收成一条轻轻起伏的细线。画面一直连续地动,样本之间平滑过渡 ——
 * 以前的方块点阵 / 时间均衡器以「最后一个样本」为时间轴终点,服务模式每秒一个样本
 * ⇒ 整张图每秒跳一格、中间完全静止,五轮只改了外观、运动方式一直没变。
 *
 * 方向对齐卡片上 `UP` / `DOWN` 两个词的字面位置;绿 = 下载 / 蓝 = 上传全 App 统一,
 * 上传用 app 的上传蓝(「蓝色采用 app 所用的蓝色」)。
 *
 * 数据层(聚合器、服务模式取数、共用标尺、闲置 / 过期 / 断连三态)沿用;刻度从对数改为**平方根**、
 * 下限 256 KiB(对数下峰值的一半就显示到九成高,高低差被压扁)。
 */

import { hexToRgb } from '../utils/color.js';
import { Bus, Events } from '../ui/events.js';

/* ------------------------------------------------------------------ */
/*  Types and constants                                                */
/* ------------------------------------------------------------------ */

/** @typedef {{ r: number, g: number, b: number }} Rgb */
/** @typedef {{ up: number, down: number, upPeak?: number, downPeak?: number, time: number }} TrafficPoint */
/**
 * 颜色:`down` / `up` 在中线侧,`*Tip` 在波尖;`baseline` 是中线。
 * @typedef {{ down: Rgb, downTip: Rgb, up: Rgb, upTip: Rgb, baseline: Rgb }} TrafficPalette
 */
/**
 * @typedef {{
 *   width: number,
 *   height: number,
 *   centerY: number,
 *   laneHeight: number,
 *   steps: number,
 * }} WaveLayout
 */
/**
 * 一个游动的波峰:位置 `x`(0..1,可略出界)、宽 `w`、高 `a`、游动方向 `vx`、起伏相位 `ph` 与频率 `f`。
 * @typedef {{ x: number, w: number, a: number, vx: number, ph: number, f: number }} WaveBump
 */
/**
 * @typedef {{
 *   current: number,
 *   target: number,
 *   lastTargetAt: number,
 *   lastValue: number,
 * }} ChannelState
 */

const MAX_DATA_POINTS = 120;
const HISTORY_WINDOW_MS = 12_000;
const COLOR_LERP_DURATION = 400;
/** 下限 256 KiB(以前 64 KiB)—— 空闲时只是一条轻轻起伏的细线,不被涓流撑起来。 */
const MIN_VISUAL_SCALE = 256 * 1024;
const PEAK_HOLD_MS = 2000;
const SHARED_SCALE_RELEASE_MS = 12_000;
/** 对比页的参数:上升 180ms、回落 700ms。 */
const ATTACK_MS = 180;
const RELEASE_MS = 700;
const IDLE_GRACE_MS = 4000;
const NON_IDLE_BPS = 256;
const STALE_MIN_MS = 2500;
/**
 * ⭐ 有流量时上限每秒 30 帧;没有流量(空闲 / 过期)时**不保持动画**,
 * 只画一帧静止画面 —— 以前空闲也按 30 帧画、有流量 60 帧,控制台是默认页,窗口开着就一直在算曲线。
 */
const FRAME_MS_ACTIVE = 1000 / 30;
/** 波尖离画布上 / 下边缘留的空隙(CSS px)。 */
const WAVE_EDGE_PADDING = 3;
/** 横向采样点下限;宽画布每 3px 一个点。 */
const WAVE_MIN_STEPS = 48;
const WAVE_LAYERS = 3;
const WAVE_BUMPS = 5;
/** 三层的透明度(第一层最实、描边)。 */
const WAVE_LAYER_ALPHA = Object.freeze([0.55, 0.32, 0.22]);
/** 空闲时保留的振幅(占泳道高度的比例)—— 「还活着」的呼吸,不是数据。 */
export const WAVE_MIN_AMPLITUDE = 0.025;
/** 波峰叠加高度的软上限拐点:以下原样,以上平滑压向 1(见 {@link softCapWave})。 */
const WAVE_SOFT_KNEE = 0.8;
const TRAFFIC_SCALE_TIERS = Object.freeze([
  256 * 1024,
  512 * 1024,
  1024 * 1024,
  2 * 1024 * 1024,
  4 * 1024 * 1024,
  8 * 1024 * 1024,
  16 * 1024 * 1024,
  32 * 1024 * 1024,
  64 * 1024 * 1024,
  128 * 1024 * 1024,
  256 * 1024 * 1024,
  512 * 1024 * 1024,
  1024 * 1024 * 1024,
]);
/** Baseline dims when the transport is down, so "no traffic" and "not connected" stay distinct. */
const BASELINE_DISCONNECTED_ALPHA = 0.5;
/** A connected stream that goes quiet keeps its waves, dimmed. */
const BASELINE_STALE_ALPHA = 0.32;

/**
 * The palette's field set, declared **once** (①):clone / lerp / updateChartTheme 都遍历它,
 * 漏改写不出来。
 */
const PALETTE_TOKENS = Object.freeze({
  down: '--traffic-wave-down',
  downTip: '--traffic-wave-down-tip',
  up: '--traffic-wave-up',
  upTip: '--traffic-wave-up-tip',
  baseline: '--traffic-baseline',
});
/** @type {(keyof TrafficPalette)[]} */
export const PALETTE_KEYS = /** @type {any} */ (Object.freeze(Object.keys(PALETTE_TOKENS)));

/**
 * Built-in palette used when a theme token is missing or unparseable (= the dark theme's tokens).
 * Exported so a test can assert it carries **exactly** [`PALETTE_KEYS`].
 * @returns {TrafficPalette}
 */
export function defaultPalette() {
  return {
    down: { r: 74, g: 222, b: 128 },
    downTip: { r: 190, g: 242, b: 100 },
    up: { r: 59, g: 130, b: 246 },
    upTip: { r: 59, g: 130, b: 246 },
    baseline: { r: 255, g: 255, b: 255 },
  };
}

/**
 * 深色主题下顶层描边往白色提亮的比例(浅色主题不提亮,往白走会在白卡片上消失)。
 * 上传只提 10%:它是 app 的上传蓝,提多了就发淡。
 */
const STROKE_LIFT_DARK = Object.freeze({ down: 0.3, up: 0.1 });

/** @returns {ChannelState} */
function createChannelState() {
  return { current: 0, target: 0, lastTargetAt: 0, lastValue: 0 };
}

/* ------------------------------------------------------------------ */
/*  Pure helpers (exported for focused tests)                          */
/* ------------------------------------------------------------------ */

/** @param {number} value */
function clamp01(value) {
  return Math.min(1, Math.max(0, Number.isFinite(value) ? value : 0));
}

/** @param {number} value @param {number} minimum @param {number} maximum */
function clamp(value, minimum, maximum) {
  return Math.min(maximum, Math.max(minimum, value));
}

/**
 * Smoothly map a value from zero to one between two edges.
 * @param {number} edge0
 * @param {number} edge1
 * @param {number} value
 */
export function smoothstep(edge0, edge1, value) {
  const lower = Number.isFinite(edge0) ? edge0 : 0;
  const upper = Number.isFinite(edge1) ? edge1 : 1;
  if (upper <= lower) return Number(value) >= upper ? 1 : 0;
  const amount = clamp01((Number(value) - lower) / (upper - lower));
  return amount * amount * (3 - (2 * amount));
}

/**
 * Snap a CSS coordinate to the current device-pixel grid.
 * @param {number} value
 * @param {number} [dpr=1]
 */
export function snapToDevicePixel(value, dpr = 1) {
  const safeValue = Number.isFinite(value) ? value : 0;
  const scale = Math.max(1, Number.isFinite(dpr) ? dpr : 1);
  return Math.round(safeValue * scale) / scale;
}

/**
 * ⭐ bytes/s → 振幅 [0, 1],**平方根**刻度:标尺的 1/4 显示到一半高,高低差看得出。
 * (以前是对数:标尺 1 MiB/s 时 512 KiB/s 已显示到九成高,大部分时候顶在上面。)
 * @param {number} bytesPerSecond
 * @param {number} [scale=MIN_VISUAL_SCALE]
 */
export function normalizeTraffic(bytesPerSecond, scale = MIN_VISUAL_SCALE) {
  const value = Number.isFinite(bytesPerSecond) ? Math.max(0, bytesPerSecond) : 0;
  if (value === 0) return 0;
  const safeScale = Math.max(MIN_VISUAL_SCALE, Number.isFinite(scale) ? scale : 0);
  return clamp01(Math.sqrt(value / safeScale));
}

/**
 * Smooth energy with a faster attack and slower release.
 * @param {number} current
 * @param {number} target
 * @param {number} deltaMs
 * @param {number} [attackMs=ATTACK_MS]
 * @param {number} [releaseMs=RELEASE_MS]
 */
export function smoothTrafficEnergy(
  current,
  target,
  deltaMs,
  attackMs = ATTACK_MS,
  releaseMs = RELEASE_MS,
) {
  const from = clamp01(current);
  const to = clamp01(target);
  const elapsed = Math.max(0, Number.isFinite(deltaMs) ? deltaMs : 0);
  const timeConstant = Math.max(1, to > from ? attackMs : releaseMs);
  const amount = 1 - Math.exp(-elapsed / timeConstant);
  return clamp01(from + ((to - from) * amount));
}

/**
 * 画布尺寸 → 波形布局。中线在正中;上下各一条泳道,波尖离边缘留 `WAVE_EDGE_PADDING`。
 * @param {number} width
 * @param {number} height
 * @param {number} [dpr=1]
 * @returns {WaveLayout}
 */
export function buildWaveLayout(width, height, dpr = 1) {
  const safeWidth = Math.max(1, Number.isFinite(width) ? width : 1);
  const safeHeight = Math.max(1, Number.isFinite(height) ? height : 1);
  const scale = Math.max(1, Number.isFinite(dpr) ? dpr : 1);
  return {
    width: safeWidth,
    height: safeHeight,
    centerY: snapToDevicePixel(safeHeight / 2, scale),
    laneHeight: Math.max(1, (safeHeight / 2) - WAVE_EDGE_PADDING),
    steps: Math.max(WAVE_MIN_STEPS, Math.round(safeWidth / 3)),
  };
}

/**
 * 一层波的 5 个波峰(位置、宽、高、游动方向、相位、频率都随机)。`random` 可注入,测试用固定序列。
 * @param {() => number} [random=Math.random]
 * @returns {WaveBump[]}
 */
export function createWaveBumps(random = Math.random) {
  return Array.from({ length: WAVE_BUMPS }, () => ({
    x: random(),
    w: 0.07 + (random() * 0.13),
    a: 0.45 + (random() * 0.55),
    vx: (random() * 2) - 1,
    ph: random() * Math.PI * 2,
    f: 1.2 + (random() * 1.4),
  }));
}

/**
 * 推进一帧:波峰横向游动、上下起伏,速度随强度加快(就地修改)。出界的绕回另一侧。
 * @param {WaveBump[]} bumps
 * @param {number} dtSec
 * @param {number} level 0..1
 */
export function advanceWaveBumps(bumps, dtSec, level) {
  const dt = Math.max(0, Number.isFinite(dtSec) ? dtSec : 0);
  const energy = clamp01(level);
  for (const bump of bumps) {
    bump.x += bump.vx * dt * (0.03 + (0.12 * energy));
    // 绕回 [-0.2, 1.2);取模而不是加减一次 —— 一帧间隔很长(窗口刚恢复)时也绕得回来
    bump.x = ((((bump.x + 0.2) % 1.4) + 1.4) % 1.4) - 0.2;
    bump.ph += dt * bump.f * (0.6 + (2.2 * energy));
  }
}

/**
 * 强度 → 振幅:空闲时保留 `WAVE_MIN_AMPLITUDE` 的呼吸。
 * @param {number} level 0..1
 */
export function waveAmplitude(level) {
  return WAVE_MIN_AMPLITUDE + ((1 - WAVE_MIN_AMPLITUDE) * clamp01(level));
}

/**
 * ⭐ 波峰叠加高度 → 0..1(软上限)。以前是 `Math.min(1, raw)`:几个波峰叠在一起超过 1 的部分被直接削平,
 * 波尖成了一段平顶 —— 流量大时振幅接近满格,平顶贴着泳道顶部,看起来像曲线被截断。
 * 现在拐点以下原样,以上按指数平滑压向 1、永远到不了 1;拐点处高度与斜率都连续(没有折角)。
 * @param {number} raw ≥ 0
 */
export function softCapWave(raw) {
  const value = Math.max(0, Number.isFinite(raw) ? raw : 0);
  if (value <= WAVE_SOFT_KNEE) return value;
  const room = 1 - WAVE_SOFT_KNEE;
  return WAVE_SOFT_KNEE + (room * (1 - Math.exp(-(value - WAVE_SOFT_KNEE) / room)));
}

/**
 * ⭐ 一层波在横向位置 `x`(0..1)处的高度(0..1,已乘振幅与两端收口)。**渲染器与测试共用这一个函数**
 * (§11 的教训:测试别把公式再抄一遍)。
 * @param {WaveBump[]} bumps
 * @param {number} x
 * @param {number} amplitude 0..1
 */
export function waveHeightAt(bumps, x, amplitude) {
  let sum = 0;
  for (const bump of bumps) {
    const d = (x - bump.x) / bump.w;
    sum += bump.a * Math.exp(-d * d) * (0.7 + (0.3 * Math.sin(bump.ph + (x * 9))));
  }
  const envelope = Math.sin(Math.PI * clamp01(x));
  return softCapWave(Math.max(0, sum) * 0.75) * envelope * clamp01(amplitude);
}

/**
 * 一层波的轮廓线纵坐标(CSS px),写进 `out`(长度 `layout.steps + 1`,复用、帧内零分配)。
 * `direction` = -1 画在中线上方(上传),+1 画在下方(下载)。
 * @param {Float32Array} out
 * @param {WaveLayout} layout
 * @param {WaveBump[]} bumps
 * @param {number} amplitude
 * @param {-1|1} direction
 */
export function fillWaveYs(out, layout, bumps, amplitude, direction) {
  const steps = Math.min(layout.steps, out.length - 1);
  for (let i = 0; i <= steps; i++) {
    const h = waveHeightAt(bumps, i / steps, amplitude);
    out[i] = layout.centerY + (direction * (1 + (h * layout.laneHeight)));
  }
  return steps;
}

/**
 * 下一帧隔多久画(ms);`null` = 不保持动画(只在有新样本 / 主题变化时画一次)。
 * 不可见(窗口隐藏、不在控制台页)、系统要求减少动态效果、断连(波形本来就不画)、
 * ⭐ 没有流量(波形停住)⇒ 不保持。
 * @param {{ visible: boolean, reducedMotion: boolean, wavesAlpha: number, live: boolean }} state
 * @returns {number | null}
 */
export function waveFrameInterval({ visible, reducedMotion, wavesAlpha, live }) {
  if (!visible || reducedMotion || !(wavesAlpha > 0) || !live) return null;
  return FRAME_MS_ACTIVE;
}

/**
 * Select the smallest shared tier that can display the observed rate.
 * @param {number} observedRate
 */
export function getTrafficScaleTier(observedRate) {
  const observed = Math.max(MIN_VISUAL_SCALE, safeTrafficNumber(observedRate));
  return TRAFFIC_SCALE_TIERS.find((tier) => tier >= observed)
    || Math.pow(2, Math.ceil(Math.log2(observed)));
}

/**
 * Raise a shared scale immediately and release it slowly toward the current tier.
 * @param {number} previousScale
 * @param {number} observedRate
 * @param {number} deltaMs
 * @param {boolean} [allowRelease=true]
 */
export function updateSharedTrafficScale(
  previousScale,
  observedRate,
  deltaMs,
  allowRelease = true,
) {
  const previous = Math.max(MIN_VISUAL_SCALE, safeTrafficNumber(previousScale));
  const target = getTrafficScaleTier(observedRate);
  if (target >= previous) return target;
  if (!allowRelease) return previous;
  const elapsed = Math.max(0, Number.isFinite(deltaMs) ? deltaMs : 0);
  const amount = 1 - Math.exp(-elapsed / SHARED_SCALE_RELEASE_MS);
  return Math.max(target, previous + ((target - previous) * amount));
}

/** @param {unknown} value */
function safeTrafficNumber(value) {
  const numeric = Number(value);
  return Number.isFinite(numeric) ? Math.max(0, numeric) : 0;
}

/**
 * Retain a predecessor around the fixed history window and cap the length.
 * @param {TrafficPoint[]} history
 * @param {number} now
 * @param {number} [windowMs=HISTORY_WINDOW_MS]
 * @param {number} [maximum=MAX_DATA_POINTS]
 */
export function trimTrafficHistory(
  history,
  now,
  windowMs = HISTORY_WINDOW_MS,
  maximum = MAX_DATA_POINTS,
) {
  if (!history.length) return [];
  const safeNow = Number.isFinite(now) ? now : history[history.length - 1].time;
  const cutoff = safeNow - Math.max(1, Number.isFinite(windowMs) ? windowMs : HISTORY_WINDOW_MS);
  let firstIndex = 0;
  while (firstIndex < history.length - 1 && history[firstIndex + 1].time < cutoff) {
    firstIndex += 1;
  }
  const retained = history.slice(firstIndex);
  const cap = Math.max(2, Math.floor(Number.isFinite(maximum) ? maximum : MAX_DATA_POINTS));
  return retained.length > cap ? retained.slice(-cap) : retained;
}

/**
 * True when no non-idle sample exists or the grace period has elapsed.
 * @param {number} lastNonIdleAt
 * @param {number} now
 * @param {number} [graceMs=IDLE_GRACE_MS]
 */
export function isTrafficIdleAt(lastNonIdleAt, now, graceMs = IDLE_GRACE_MS) {
  if (!(lastNonIdleAt > 0)) return true;
  const elapsed = Math.max(0, (Number.isFinite(now) ? now : 0) - lastNonIdleAt);
  return elapsed >= Math.max(0, Number.isFinite(graceMs) ? graceMs : IDLE_GRACE_MS);
}

/**
 * Opacity of the two independent render layers for a transport state.
 *
 * The centre baseline is the card's RESTING state, so it is deliberately not gated on the wave
 * opacity. The two layers only diverge at `disconnected`, where the waves must vanish outright
 * while the line stays — dimmed, which is the ONLY thing separating "connected but nothing
 * flowing" from "transport is down".
 * @param {'live'|'idle'|'stale'|'disconnected'} state
 * @returns {{ baseline: number, waves: number }}
 */
export function resolveTrafficLayerAlphas(state) {
  if (state === 'stale') {
    return { baseline: BASELINE_STALE_ALPHA, waves: BASELINE_STALE_ALPHA };
  }
  if (state === 'disconnected') {
    return { baseline: BASELINE_DISCONNECTED_ALPHA, waves: 0 };
  }
  return { baseline: 1, waves: 1 };
}

/* ------------------------------------------------------------------ */
/*  Mutable chart state                                                */
/* ------------------------------------------------------------------ */

/** @type {TrafficPoint[]} */
let trafficHistory = [];
/** @type {{up: ChannelState, down: ChannelState}} */
let channels = { up: createChannelState(), down: createChannelState() };
/** 每个方向 3 层波,各自 5 个波峰;整个会话保留(换布局不重置,画面不会跳)。 */
const waveBumps = {
  up: Array.from({ length: WAVE_LAYERS }, () => createWaveBumps()),
  down: Array.from({ length: WAVE_LAYERS }, () => createWaveBumps()),
};

/** @type {HTMLCanvasElement | null} */
let canvas = null;
/** @type {CanvasRenderingContext2D | null} */
let ctx = null;
/** @type {WaveLayout | null} */
let waveLayout = null;
/** 轮廓线纵坐标缓冲,随布局重建。 */
let waveYs = new Float32Array(WAVE_MIN_STEPS + 1);

/** @type {((this: Window, ev: UIEvent) => any) | null} */
let _chartResizeHandler = null;
/** @type {ResizeObserver | null} */
let _chartResizeObserver = null;
/** @type {number | null} */
let _chartFrameId = null;
/**
 * ⭐ 下一帧用定时器排到该画的时间,再请求一帧 —— 以前帧间隔没到时每次屏幕刷新都唤醒一次
 * (60 Hz 屏空转约 30 次 / 秒,144 Hz 屏约 115 次)。
 * @type {ReturnType<typeof setTimeout> | null}
 */
let _chartFrameTimer = null;
/** @type {ReturnType<typeof setTimeout> | null} */
let _chartResizeDebounce = null;
/** @type {ReturnType<typeof setTimeout> | null} */
let _idleDeadlineTimer = null;
/** @type {ReturnType<typeof setTimeout> | null} */
let _staleDeadlineTimer = null;
/** @type {Function[]} */
let _themeUnsubscribers = [];

let _isVisible = !document.hidden;
let _pendingRender = false;
let _lastFrameTime = 0;
let _lastPaintTime = 0;
let _lastNonIdleAt = 0;
let _dpr = 1;
let _canvasWidth = 0;
let _canvasHeight = 0;
let _sharedScale = MIN_VISUAL_SCALE;
let _sharedScaleHoldUntil = 0;
let _lastScaleUpdateAt = 0;
let _lastSampleWallClock = 0;
let _sampleCadenceMs = 1000;
/** @type {'live'|'idle'|'stale'|'disconnected'} */
let _trafficSourceState = 'idle';
/** 深色主题:叠加混合 + 描边提亮;浅色 / 粉色:普通混合。 */
let _darkTheme = true;

/** @type {MediaQueryList | null} */
let _motionQuery = null;
/** @type {((event: MediaQueryListEvent) => void) | null} */
let _motionChangeHandler = null;
let _reducedMotion = false;

let currentPalette = defaultPalette();
let targetPalette = defaultPalette();
let paletteTransitionFrom = defaultPalette();
let paletteTransitionStart = 0;
let isPaletteTransitioning = false;

/* ------------------------------------------------------------------ */
/*  Palette helpers                                                    */
/* ------------------------------------------------------------------ */

/** @param {Rgb} color @param {number} [alpha=1] */
function rgba(color, alpha = 1) {
  return `rgba(${color.r},${color.g},${color.b},${alpha})`;
}

/** @param {Rgb} from @param {Rgb} to @param {number} amount @returns {Rgb} */
function lerpColor(from, to, amount) {
  return {
    r: Math.round(from.r + ((to.r - from.r) * amount)),
    g: Math.round(from.g + ((to.g - from.g) * amount)),
    b: Math.round(from.b + ((to.b - from.b) * amount)),
  };
}

/** @param {TrafficPalette} palette @returns {TrafficPalette} */
function clonePalette(palette) {
  const out = /** @type {TrafficPalette} */ ({});
  for (const key of PALETTE_KEYS) out[key] = { ...palette[key] };
  return out;
}

/** @param {TrafficPalette} from @param {TrafficPalette} to @param {number} amount */
function lerpPalette(from, to, amount) {
  const out = /** @type {TrafficPalette} */ ({});
  for (const key of PALETTE_KEYS) out[key] = lerpColor(from[key], to[key], amount);
  return out;
}

/** @param {TrafficPalette} next */
function beginPaletteTransition(next) {
  targetPalette = clonePalette(next);
  if (_reducedMotion) {
    currentPalette = clonePalette(next);
    paletteTransitionFrom = clonePalette(next);
    isPaletteTransitioning = false;
    return;
  }
  paletteTransitionFrom = clonePalette(currentPalette);
  paletteTransitionStart = performance.now();
  isPaletteTransitioning = true;
}

/** @param {number} now */
function tickPaletteTransition(now) {
  if (!isPaletteTransitioning) return;
  const raw = clamp01((now - paletteTransitionStart) / COLOR_LERP_DURATION);
  currentPalette = lerpPalette(paletteTransitionFrom, targetPalette, smoothstep(0, 1, raw));
  if (raw >= 1) isPaletteTransitioning = false;
}

/** Re-read the wave and baseline colours from the active theme. */
export function updateChartTheme() {
  const style = getComputedStyle(document.documentElement);
  const fallback = defaultPalette();
  const next = /** @type {TrafficPalette} */ ({});
  for (const key of PALETTE_KEYS) {
    next[key] = hexToRgb(style.getPropertyValue(PALETTE_TOKENS[key]).trim()) || fallback[key];
  }
  _darkTheme = document.documentElement.classList.contains('dark');
  beginPaletteTransition(next);
  scheduleRender();
}

/* ------------------------------------------------------------------ */
/*  Idle / stale deadlines                                            */
/* ------------------------------------------------------------------ */

function clearIdleDeadline() {
  if (_idleDeadlineTimer) {
    clearTimeout(_idleDeadlineTimer);
    _idleDeadlineTimer = null;
  }
}

/** Wake the renderer once grace expires without keeping RAF alive in reduced-motion. */
function scheduleIdleDeadline() {
  clearIdleDeadline();
  if (!(_lastNonIdleAt > 0)) return;

  const arm = () => {
    const now = performance.now();
    const remaining = IDLE_GRACE_MS - Math.max(0, now - _lastNonIdleAt);
    if (remaining > 1) {
      _idleDeadlineTimer = setTimeout(arm, remaining);
      return;
    }

    _idleDeadlineTimer = null;
    if (_trafficSourceState === 'live') _trafficSourceState = 'idle';
    scheduleRender();
  };

  const remaining = IDLE_GRACE_MS - Math.max(0, performance.now() - _lastNonIdleAt);
  _idleDeadlineTimer = setTimeout(arm, Math.max(0, remaining));
}

function clearStaleDeadline() {
  if (_staleDeadlineTimer) {
    clearTimeout(_staleDeadlineTimer);
    _staleDeadlineTimer = null;
  }
}

/**
 * True when no sample has arrived within the cadence-aware stale window.
 * @param {number} lastSampleAt
 * @param {number} now
 * @param {number} [cadenceMs=1000]
 */
export function isTrafficSampleStale(lastSampleAt, now, cadenceMs = 1000) {
  if (!(lastSampleAt > 0)) return false;
  const staleAfter = Math.max(STALE_MIN_MS, Math.max(1, cadenceMs) * 2.5);
  return Math.max(0, now - lastSampleAt) >= staleAfter;
}

function scheduleStaleDeadline() {
  clearStaleDeadline();
  if (!(_lastSampleWallClock > 0)) return;
  const staleAfter = Math.max(STALE_MIN_MS, _sampleCadenceMs * 2.5);
  _staleDeadlineTimer = setTimeout(() => {
    _staleDeadlineTimer = null;
    if (!isTrafficSampleStale(_lastSampleWallClock, Date.now(), _sampleCadenceMs)) {
      scheduleStaleDeadline();
      return;
    }
    if (_trafficSourceState !== 'disconnected') _trafficSourceState = 'stale';
    scheduleRender();
  }, staleAfter);
}

/**
 * Synchronize transport lifecycle without importing websocket.js and creating a cycle.
 * @param {'connected'|'connecting'|'reconnecting'|'disconnected'} state
 */
export function setTrafficConnectionState(state) {
  if (state !== 'connected') {
    // A transport transition means the displayed rates are no longer current.
    // Clear immediately; cadence-based `stale` is reserved for an open stream
    // that temporarily stops producing samples.
    clearTrafficHistory();
    _trafficSourceState = 'disconnected';
    scheduleRender();
    return;
  }

  _trafficSourceState = trafficHistory.length ? 'live' : 'idle';
  if (_lastSampleWallClock > 0) scheduleStaleDeadline();
  scheduleRender();
}

/* ------------------------------------------------------------------ */
/*  Lifecycle                                                          */
/* ------------------------------------------------------------------ */

function _onVisibilityChange() {
  const wasHidden = !_isVisible;
  _isVisible = !document.hidden;
  if (wasHidden && _isVisible) {
    const hadPendingRender = _pendingRender;
    _pendingRender = false;
    _lastFrameTime = 0;
    if (hadPendingRender || canvas) scheduleRender();
  }
}

function _initVisibilityListener() {
  _isVisible = !document.hidden;
  _pendingRender = false;
  document.addEventListener('visibilitychange', _onVisibilityChange);
}

function _destroyVisibilityListener() {
  document.removeEventListener('visibilitychange', _onVisibilityChange);
}

function _initMotionPreference() {
  if (typeof window.matchMedia !== 'function') return;
  _motionQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
  _reducedMotion = _motionQuery.matches;
  _motionChangeHandler = (event) => {
    _reducedMotion = event.matches;
    if (_reducedMotion) {
      currentPalette = clonePalette(targetPalette);
      isPaletteTransitioning = false;
      channels.up.current = channels.up.target;
      channels.down.current = channels.down.target;
    }
    _lastFrameTime = 0;
    scheduleRender();
  };

  if (typeof _motionQuery.addEventListener === 'function') {
    _motionQuery.addEventListener('change', _motionChangeHandler);
  } else {
    _motionQuery.addListener(_motionChangeHandler);
  }
}

function _destroyMotionPreference() {
  if (_motionQuery && _motionChangeHandler) {
    if (typeof _motionQuery.removeEventListener === 'function') {
      _motionQuery.removeEventListener('change', _motionChangeHandler);
    } else {
      _motionQuery.removeListener(_motionChangeHandler);
    }
  }
  _motionQuery = null;
  _motionChangeHandler = null;
  _reducedMotion = false;
}

/** Bind to #trafficChart and start the responsive renderer. */
export function initChart() {
  cleanupChart();

  canvas = /** @type {HTMLCanvasElement | null} */ (document.getElementById('trafficChart'));
  if (!canvas) return;
  ctx = canvas.getContext('2d');
  if (!ctx) {
    canvas = null;
    return;
  }

  _initMotionPreference();
  _initVisibilityListener();
  _themeUnsubscribers = [
    Bus.on(Events.THEME_MODE_CHANGED, updateChartTheme),
  ];
  updateChartTheme();

  // 不在控制台页时卡片是 display:none,尺寸为 0 ⇒ 这里不排帧;切回控制台时尺寸变化,
  // ResizeObserver 再触发一次 ⇒ 动画自动恢复(配合 `isCanvasShown` 停帧)。
  const resize = () => {
    if (_chartResizeDebounce) clearTimeout(_chartResizeDebounce);
    _chartResizeDebounce = setTimeout(() => {
      if (!canvas || !ctx) return;
      const rect = canvas.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;

      _dpr = Math.max(1, window.devicePixelRatio || 1);
      _canvasWidth = rect.width;
      _canvasHeight = rect.height;
      canvas.width = Math.max(1, Math.round(rect.width * _dpr));
      canvas.height = Math.max(1, Math.round(rect.height * _dpr));
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.scale(_dpr, _dpr);
      waveLayout = buildWaveLayout(rect.width, rect.height, _dpr);
      waveYs = new Float32Array(waveLayout.steps + 1);
      _lastFrameTime = 0;
      _lastPaintTime = 0;
      scheduleRender();
    }, 100);
  };

  _chartResizeHandler = resize;
  window.addEventListener('resize', resize);
  _chartResizeObserver = new ResizeObserver(resize);
  _chartResizeObserver.observe(canvas.parentElement || canvas);
  resize();
}

/** Release all chart resources. */
export function cleanupChart() {
  _destroyVisibilityListener();
  _destroyMotionPreference();

  if (_chartFrameId !== null) {
    cancelAnimationFrame(_chartFrameId);
    _chartFrameId = null;
  }
  if (_chartFrameTimer !== null) {
    clearTimeout(_chartFrameTimer);
    _chartFrameTimer = null;
  }
  if (_chartResizeDebounce) {
    clearTimeout(_chartResizeDebounce);
    _chartResizeDebounce = null;
  }
  clearIdleDeadline();
  clearStaleDeadline();
  if (_chartResizeHandler) {
    window.removeEventListener('resize', _chartResizeHandler);
    _chartResizeHandler = null;
  }
  if (_chartResizeObserver) {
    _chartResizeObserver.disconnect();
    _chartResizeObserver = null;
  }
  _themeUnsubscribers.forEach((unsubscribe) => unsubscribe());
  _themeUnsubscribers = [];

  canvas = null;
  ctx = null;
  waveLayout = null;
  _canvasWidth = 0;
  _canvasHeight = 0;
  _lastFrameTime = 0;
  _lastPaintTime = 0;
  _pendingRender = false;
}

/* ------------------------------------------------------------------ */
/*  Data input                                                         */
/* ------------------------------------------------------------------ */

/** @param {ChannelState} channel @param {number} value @param {number} scale @param {number} now */
function updateChannelTarget(channel, value, scale, now) {
  channel.target = normalizeTraffic(value, scale);
  channel.lastValue = value;
  channel.lastTargetAt = now;
}

/** @param {number} observed @param {number} now */
function updateSharedScaleTarget(observed, now) {
  const elapsed = _lastScaleUpdateAt > 0 ? Math.min(5000, Math.max(0, now - _lastScaleUpdateAt)) : 500;
  const nextTier = getTrafficScaleTier(observed);
  if (nextTier > _sharedScale) {
    _sharedScale = nextTier;
    _sharedScaleHoldUntil = now + PEAK_HOLD_MS;
  } else {
    _sharedScale = updateSharedTrafficScale(
      _sharedScale,
      observed,
      elapsed,
      now > _sharedScaleHoldUntil,
    );
  }
  _lastScaleUpdateAt = now;
}

/** @param {string} upText @param {string} downText */
function updateSpeedReadout(upText, downText) {
  const upValEl = document.getElementById('speed-up-val');
  const upUnitEl = document.getElementById('speed-up-unit');
  const downValEl = document.getElementById('speed-down-val');
  const downUnitEl = document.getElementById('speed-down-unit');

  if (upValEl && upUnitEl) {
    const parts = String(upText || '0.00 B/s').split(' ');
    upValEl.textContent = parts[0] || '0.00';
    upUnitEl.textContent = parts[1] || 'B/s';
  }
  if (downValEl && downUnitEl) {
    const parts = String(downText || '0.00 B/s').split(' ');
    downValEl.textContent = parts[0] || '0.00';
    downUnitEl.textContent = parts[1] || 'B/s';
  }
}

/**
 * Add a real traffic sample and update both the waves and the numeric readout.
 * @param {{
 *   up: string,
 *   down: string,
 *   raw: {up: number, down: number},
 *   peak?: {up?: number, down?: number},
 *   sampledAt?: number,
 *   cadenceMs?: number,
 * }} data
 */
export function updateTrafficData(data) {
  const rawUp = safeTrafficNumber(data?.raw?.up);
  const rawDown = safeTrafficNumber(data?.raw?.down);
  const peakUp = Math.max(rawUp, safeTrafficNumber(data?.peak?.up));
  const peakDown = Math.max(rawDown, safeTrafficNumber(data?.peak?.down));
  const monotonicNow = performance.now();
  const candidateTime = Number.isFinite(data?.sampledAt) ? Number(data.sampledAt) : Date.now();
  const wallClockNow = Math.max(_lastSampleWallClock, candidateTime);

  _sampleCadenceMs = clamp(
    Number.isFinite(data?.cadenceMs) ? Number(data.cadenceMs) : _sampleCadenceMs,
    100,
    10_000,
  );
  _lastSampleWallClock = wallClockNow;
  _trafficSourceState = 'live';
  scheduleStaleDeadline();

  trafficHistory.push({
    up: rawUp,
    down: rawDown,
    upPeak: peakUp,
    downPeak: peakDown,
    time: wallClockNow,
  });
  trafficHistory = trimTrafficHistory(trafficHistory, wallClockNow);

  updateSharedScaleTarget(Math.max(peakUp, peakDown), monotonicNow);
  updateChannelTarget(channels.up, rawUp, _sharedScale, monotonicNow);
  updateChannelTarget(channels.down, rawDown, _sharedScale, monotonicNow);
  if ((rawUp + rawDown) > NON_IDLE_BPS) {
    _lastNonIdleAt = monotonicNow;
    scheduleIdleDeadline();
  } else if (isTrafficIdleAt(_lastNonIdleAt, monotonicNow)) {
    _trafficSourceState = 'idle';
  }

  if (_reducedMotion) {
    channels.up.current = channels.up.target;
    channels.down.current = channels.down.target;
  }

  if (!_isVisible) _pendingRender = true;
  else scheduleRender();

  updateSpeedReadout(data?.up, data?.down);
}

/** Clear history, numeric values and scale, leaving only the resting centre baseline. */
export function clearTrafficHistory() {
  trafficHistory = [];
  channels = { up: createChannelState(), down: createChannelState() };
  clearIdleDeadline();
  clearStaleDeadline();
  _lastNonIdleAt = 0;
  _lastSampleWallClock = 0;
  _sampleCadenceMs = 1000;
  _sharedScale = MIN_VISUAL_SCALE;
  _sharedScaleHoldUntil = 0;
  _lastScaleUpdateAt = 0;
  _trafficSourceState = 'idle';
  _lastFrameTime = 0;
  _lastPaintTime = 0;
  updateSpeedReadout('0.00 B/s', '0.00 B/s');
  scheduleRender();
}

/* ------------------------------------------------------------------ */
/*  Animation and rendering                                            */
/* ------------------------------------------------------------------ */

/** 卡片真的显示在屏幕上(不在控制台页时它是 display:none)。 */
function isCanvasShown() {
  return !!canvas && canvas.getClientRects().length > 0;
}

/**
 * 排一帧。`delayMs > 0` ⇒ 先等这么久(定时器)再请求那一帧;已经排了的不重复排。
 * @param {number} [delayMs]
 */
function scheduleRender(delayMs = 0) {
  if (!canvas || !ctx) return;
  if (!_isVisible) {
    _pendingRender = true;
    return;
  }
  if (_chartFrameId !== null) return;
  if (delayMs > 0) {
    if (_chartFrameTimer !== null) return;
    _chartFrameTimer = setTimeout(() => {
      _chartFrameTimer = null;
      scheduleRender();
    }, delayMs);
    return;
  }
  // 下一帧已经用定时器排好了(动画中):新样本 / 主题变化等它画,不另要一帧
  if (_chartFrameTimer !== null) return;
  _chartFrameId = requestAnimationFrame(renderFrame);
}

/** 当前帧率档位;`null` = 画完这一帧就停(等下一个样本 / 主题变化 / 重新可见)。 */
function currentFrameInterval() {
  return waveFrameInterval({
    visible: _isVisible && isCanvasShown(),
    reducedMotion: _reducedMotion,
    wavesAlpha: resolveTrafficLayerAlphas(_trafficSourceState).waves,
    live: _trafficSourceState === 'live',
  });
}

/** @param {number} now */
function renderFrame(now) {
  _chartFrameId = null;
  if (!canvas || !ctx || !_isVisible) return;

  const interval = currentFrameInterval();
  if (interval !== null && _lastPaintTime > 0 && (now - _lastPaintTime) < interval - 1) {
    // 没到该画的时间(新样本提前要了一帧):用定时器排到那一刻,不再每次屏幕刷新空转
    scheduleRender(interval - (now - _lastPaintTime));
    return;
  }

  const deltaMs = _lastFrameTime > 0 ? Math.min(100, Math.max(0, now - _lastFrameTime)) : FRAME_MS_ACTIVE;
  _lastFrameTime = now;
  _lastPaintTime = now;

  if (!_reducedMotion && interval !== null) {
    channels.up.current = smoothTrafficEnergy(channels.up.current, channels.up.target, deltaMs);
    channels.down.current = smoothTrafficEnergy(channels.down.current, channels.down.target, deltaMs);
    for (const layer of waveBumps.up) advanceWaveBumps(layer, deltaMs / 1000, channels.up.current);
    for (const layer of waveBumps.down) advanceWaveBumps(layer, deltaMs / 1000, channels.down.current);
  } else if (!_reducedMotion) {
    // ⭐ 不在动画里(没有流量 / 过期)⇒ 波峰不前进、能量直接落到目标 —— 画出来的是一帧静止画面,
    // 每秒来一个样本时也不会一跳一跳地动。
    channels.up.current = channels.up.target;
    channels.down.current = channels.down.target;
  }

  tickPaletteTransition(now);
  renderWaves();
  // 换主题时的配色渐变(400ms)同样按 30 帧排,不按屏幕刷新率
  if (isPaletteTransitioning || interval !== null) scheduleRender(interval ?? FRAME_MS_ACTIVE);
}

function renderWaves() {
  if (!canvas || !ctx || _canvasWidth <= 0 || _canvasHeight <= 0) return;
  if (!waveLayout) {
    waveLayout = buildWaveLayout(_canvasWidth, _canvasHeight, _dpr);
    waveYs = new Float32Array(waveLayout.steps + 1);
  }

  ctx.clearRect(0, 0, _canvasWidth, _canvasHeight);
  const { baseline: baselineAlpha, waves: wavesAlpha } = resolveTrafficLayerAlphas(_trafficSourceState);

  if (wavesAlpha > 0.001) {
    // ⬆ 上半 = 上传,⬇ 下半 = 下载(与卡片上 UP / DOWN 两个词的位置一致)。
    drawChannelWaves(waveLayout, 'up', -1, channels.up.current, wavesAlpha);
    drawChannelWaves(waveLayout, 'down', 1, channels.down.current, wavesAlpha);
  }
  drawBaseline(waveLayout, baselineAlpha);
}

/**
 * 一个方向的 3 层波:每层填充从中线侧(基色)渐到波尖(波尖色、更透明);第一层加一道细描边。
 * @param {WaveLayout} layout
 * @param {'up'|'down'} key
 * @param {-1|1} direction
 * @param {number} level
 * @param {number} alpha 状态透明度(过期时降暗)
 */
function drawChannelWaves(layout, key, direction, level, alpha) {
  const c = ctx;
  if (!c) return;
  const base = currentPalette[key];
  const tip = lerpColor(base, currentPalette[key === 'up' ? 'upTip' : 'downTip'], 0.8);
  const lift = _darkTheme ? STROKE_LIFT_DARK[key] : 0;
  const stroke = lerpColor(base, { r: 255, g: 255, b: 255 }, lift);
  const amplitude = waveAmplitude(level);
  const width = layout.width;

  c.save();
  c.globalCompositeOperation = _darkTheme ? 'lighter' : 'source-over';
  waveBumps[key].forEach((bumps, layer) => {
    const steps = fillWaveYs(waveYs, layout, bumps, amplitude, direction);
    const layerAlpha = WAVE_LAYER_ALPHA[layer] * alpha;
    c.beginPath();
    c.moveTo(0, layout.centerY);
    for (let i = 0; i <= steps; i++) c.lineTo((i / steps) * width, waveYs[i]);
    c.lineTo(width, layout.centerY);
    c.closePath();
    const fill = c.createLinearGradient(0, layout.centerY, 0, layout.centerY + (direction * layout.laneHeight));
    fill.addColorStop(0, rgba(base, layerAlpha * 0.9));
    fill.addColorStop(1, rgba(tip, layerAlpha * 0.25));
    c.fillStyle = fill;
    c.fill();
    if (layer === 0) {
      c.strokeStyle = rgba(stroke, 0.85 * alpha);
      c.lineWidth = 1;
      c.stroke();
    }
  });
  c.restore();
}

/** 中线:两端渐隐的一条细线 —— 卡片静止时唯一看得见的东西。 @param {WaveLayout} layout @param {number} alpha */
function drawBaseline(layout, alpha) {
  if (!ctx) return;
  const peak = (_darkTheme ? 0.35 : 0.25) * clamp01(alpha);
  const line = ctx.createLinearGradient(0, 0, layout.width, 0);
  line.addColorStop(0, rgba(currentPalette.baseline, 0));
  line.addColorStop(0.5, rgba(currentPalette.baseline, peak));
  line.addColorStop(1, rgba(currentPalette.baseline, 0));
  ctx.fillStyle = line;
  const thickness = Math.max(1 / _dpr, 0.5);
  ctx.fillRect(0, snapToDevicePixel(layout.centerY - (thickness / 2), _dpr), layout.width, thickness);
}
