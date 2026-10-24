import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  PALETTE_KEYS,
  WAVE_MIN_AMPLITUDE,
  advanceWaveBumps,
  buildWaveLayout,
  cleanupChart,
  clearTrafficHistory,
  initChart,
  createWaveBumps,
  defaultPalette,
  fillWaveYs,
  getTrafficScaleTier,
  isTrafficIdleAt,
  isTrafficSampleStale,
  normalizeTraffic,
  resolveTrafficLayerAlphas,
  setTrafficConnectionState,
  softCapWave,
  smoothstep,
  smoothTrafficEnergy,
  snapToDevicePixel,
  trimTrafficHistory,
  updateSharedTrafficScale,
  updateTrafficData,
  waveAmplitude,
  waveFrameInterval,
  waveHeightAt,
} from './traffic-chart.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const SRC = readFileSync(join(HERE, 'traffic-chart.js'), 'utf8');
const CSS = readFileSync(join(HERE, '..', 'styles.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

/** 固定的「随机」序列,波峰位置可复现。 */
const seeded = (seed = 7) => {
  let s = seed;
  return () => {
    s = (s * 16807) % 2147483647;
    return (s - 1) / 2147483646;
  };
};

// ── 液态光波 ─────────────────────────────────────────────

describe('液态光波 · 波形', () => {
  const bumps = createWaveBumps(seeded());
  const xs = Array.from({ length: 101 }, (_, i) => i / 100);
  const peakOf = (amplitude) => Math.max(...xs.map((x) => waveHeightAt(bumps, x, amplitude)));

  it('⭐ 空闲时只是一条轻轻起伏的细线;振幅随强度单调变大', () => {
    expect(waveAmplitude(0)).toBe(WAVE_MIN_AMPLITUDE);
    expect(peakOf(waveAmplitude(0))).toBeLessThanOrEqual(WAVE_MIN_AMPLITUDE);
    expect(peakOf(waveAmplitude(0))).toBeGreaterThan(0);   // 还在呼吸,不是死线
    const levels = [0, 0.2, 0.5, 0.8, 1];
    const peaks = levels.map((l) => peakOf(waveAmplitude(l)));
    for (let i = 1; i < peaks.length; i++) expect(peaks[i]).toBeGreaterThan(peaks[i - 1]);
    expect(peakOf(waveAmplitude(1))).toBeLessThanOrEqual(1);
  });

  it('两端收到中线(不会在卡片边缘截断)', () => {
    expect(waveHeightAt(bumps, 0, 1)).toBeCloseTo(0, 9);
    expect(waveHeightAt(bumps, 1, 1)).toBeCloseTo(0, 9);
  });

  // ⭐ 叠在一起的波峰不再被削平:以前 `Math.min(1, …)` 在泳道顶部留一段平顶,流量大时像曲线被截断。
  // ⛔ 回写对照:`waveHeightAt` 换回 `Math.min(1, raw)` ⇒ 第二条(圆顶)变红;第一条直接钉住软上限函数本身。
  it('⭐ 软上限:拐点以下原样;以上平滑压向 1、严格递增、永不到 1;拐点处没有折角', () => {
    for (const raw of [0, 0.1, 0.4, 0.79, 0.8]) expect(softCapWave(raw)).toBeCloseTo(raw, 12);
    let prev = softCapWave(0.8);
    // 5 个波峰全叠满也只有 5 × 1 × 1 × 0.75 = 3.75
    for (let raw = 0.81; raw <= 3.75; raw += 0.01) {
      const h = softCapWave(raw);
      expect(h).toBeGreaterThan(prev);
      expect(h).toBeLessThan(1);
      prev = h;
    }
    const e = 1e-6;
    expect((softCapWave(0.8 + e) - softCapWave(0.8)) / e).toBeCloseTo(1, 4);
  });

  it('⭐ 两个最高的波峰叠在正中 ⇒ 圆顶,不是平台', () => {
    // 起伏都在最高处:叠加和 2 × 0.75 = 1.5(以前削成 1)
    const twin = [0, 1].map(() => ({ x: 0.5, w: 0.15, a: 1, vx: 0, ph: (Math.PI / 2) - 4.5, f: 1 }));
    // 去掉两端收口,只看叠加后的形状
    const shape = (x) => waveHeightAt(twin, x, 1) / Math.sin(Math.PI * x);
    const near = Array.from({ length: 21 }, (_, i) => 0.45 + (i * 0.005));
    expect(near.filter((x) => shape(x) >= 1 - 1e-9)).toEqual([]);   // 以前这一段全是 1(平顶)
    expect(shape(0.45)).toBeLessThan(shape(0.475));
    expect(shape(0.475)).toBeLessThan(shape(0.5));
  });

  it('⭐ 上传画在中线上方、下载画在下方,波尖不出画布', () => {
    const layout = buildWaveLayout(400, 100, 1);
    const out = new Float32Array(layout.steps + 1);
    const steps = fillWaveYs(out, layout, bumps, 1, -1);
    const up = [...out.slice(0, steps + 1)];
    fillWaveYs(out, layout, bumps, 1, 1);
    const down = [...out.slice(0, steps + 1)];
    expect(up.every((y) => y < layout.centerY)).toBe(true);
    expect(down.every((y) => y > layout.centerY)).toBe(true);
    expect(Math.min(...up)).toBeGreaterThanOrEqual(0);
    expect(Math.max(...down)).toBeLessThanOrEqual(layout.height);
  });

  it('布局:中线在正中,宽画布每 3px 一个采样点,窄画布不少于 48 个', () => {
    const wide = buildWaveLayout(420, 98, 1.5);
    expect(wide.centerY * 1.5).toBe(Math.round(wide.centerY * 1.5));
    expect(wide.steps).toBe(140);
    expect(buildWaveLayout(120, 98, 1).steps).toBe(48);
    expect(wide.laneHeight).toBeGreaterThan(40);
  });

  it('波峰游动随强度加快;出界绕回另一侧', () => {
    const slow = createWaveBumps(seeded(3));
    const fast = createWaveBumps(seeded(3));
    advanceWaveBumps(slow, 0.5, 0);
    advanceWaveBumps(fast, 0.5, 1);
    const moved = (a, b) => a.reduce((n, bump, i) => n + Math.abs(bump.ph - b[i].ph), 0);
    const base = createWaveBumps(seeded(3));
    expect(moved(fast, base)).toBeGreaterThan(moved(slow, base));
    const edge = [{ x: 1.19, w: 0.1, a: 1, vx: 1, ph: 0, f: 1 }];
    advanceWaveBumps(edge, 10, 1);
    expect(edge[0].x).toBeGreaterThanOrEqual(-0.2);
    expect(edge[0].x).toBeLessThanOrEqual(1.2);
  });
});

describe('液态光波 · 帧率与停帧', () => {
  // ⭐ 有流量上限 30 帧;没有流量 / 过期时不保持动画,只画一帧静止画面。
  // ⛔ 回写对照:空闲改回 30 帧、有流量改回 60 帧 ⇒ 红。
  it('⭐ 有流量上限 30 帧;没有流量 / 过期不保持动画', () => {
    expect(waveFrameInterval({ visible: true, reducedMotion: false, wavesAlpha: 1, live: true })).toBeCloseTo(1000 / 30);
    expect(waveFrameInterval({ visible: true, reducedMotion: false, wavesAlpha: 1, live: false })).toBeNull();
    expect(waveFrameInterval({
      visible: true, reducedMotion: false, wavesAlpha: resolveTrafficLayerAlphas('stale').waves, live: false,
    })).toBeNull();
  });

  it('⭐ 不可见 / 减少动态效果 / 断连(波形不画)时不保持动画', () => {
    expect(waveFrameInterval({ visible: false, reducedMotion: false, wavesAlpha: 1, live: true })).toBeNull();
    expect(waveFrameInterval({ visible: true, reducedMotion: true, wavesAlpha: 1, live: true })).toBeNull();
    expect(waveFrameInterval({
      visible: true, reducedMotion: false, wavesAlpha: resolveTrafficLayerAlphas('disconnected').waves, live: false,
    })).toBeNull();
  });

  it('渲染器用的就是这几个函数(不在别处另写一份公式)', () => {
    expect(SRC).toMatch(/fillWaveYs\(waveYs, layout, bumps, amplitude, direction\)/);
    expect(SRC).toMatch(/const amplitude = waveAmplitude\(level\);/);
    expect(SRC).toMatch(/return waveFrameInterval\(\{/);
    expect(SRC).toMatch(/visible: _isVisible && isCanvasShown\(\)/);
    // 上传在上(-1)、下载在下(+1):与卡片上 UP / DOWN 两个词的位置一致
    expect(SRC).toMatch(/drawChannelWaves\(waveLayout, 'up', -1, channels\.up\.current, wavesAlpha\)/);
    expect(SRC).toMatch(/drawChannelWaves\(waveLayout, 'down', 1, channels\.down\.current, wavesAlpha\)/);
    expect(SRC).not.toMatch(/Math\.log1p/);
    // 方块点阵整个退役
    expect(SRC).not.toMatch(/buildEqualizerLayout|solidSlabHeight|EQUALIZER_/);
  });
});

describe('液态光波 · 颜色(蓝色用 app 的蓝)', () => {
  /** 同一选择器可能有多块(`:root` 就有好几块)⇒ 合并全部块里的声明。 @param {string} selector */
  const tokensIn = (selector) => {
    /** @type {Record<string, string>} */
    const tokens = {};
    let at = CSS.indexOf(`\n${selector} {`);
    expect(at, selector).toBeGreaterThanOrEqual(0);
    while (at >= 0) {
      const body = CSS.slice(CSS.indexOf('{', at) + 1, CSS.indexOf('}', at));
      for (const m of body.matchAll(/(--[\w-]+):\s*([^;]+);/g)) tokens[m[1]] = m[2].trim();
      at = CSS.indexOf(`\n${selector} {`, at + 1);
    }
    return tokens;
  };

  it('⭐ 三套主题都声明全部颜色;上传 = app 的上传蓝 --speed-up(中线到波尖同一个蓝)', () => {
    const root = tokensIn(':root');
    const speedUp = root['--speed-up'];
    expect(speedUp).toMatch(/^#[0-9a-f]{6}$/i);
    for (const selector of [':root', 'html:not(.dark)', 'html.theme-pink:not(.dark)']) {
      const tokens = tokensIn(selector);
      for (const name of ['--traffic-wave-down', '--traffic-wave-down-tip', '--traffic-wave-up', '--traffic-wave-up-tip', '--traffic-baseline']) {
        expect(tokens[name], `${selector} ${name}`).toMatch(/^#[0-9a-f]{6}$/i);
      }
      expect(tokens['--traffic-wave-up'], selector).toBe(speedUp);
      expect(tokens['--traffic-wave-up-tip'], selector).toBe(speedUp);
    }
    // 深色主题的绿 = 对比页上选定的那组
    expect(root['--traffic-wave-down']).toBe('#4ade80');
    expect(root['--traffic-wave-down-tip']).toBe('#bef264');
  });

  it('默认调色板 = 深色主题的值;字段集只声明一次', () => {
    expect(Object.keys(defaultPalette()).sort()).toEqual([...PALETTE_KEYS].sort());
    expect([...PALETTE_KEYS].sort()).toEqual(['baseline', 'down', 'downTip', 'up', 'upTip']);
    expect(defaultPalette().up).toEqual({ r: 59, g: 130, b: 246 });
    for (const [key, color] of Object.entries(defaultPalette())) {
      for (const ch of ['r', 'g', 'b']) {
        expect(Number.isInteger(color[ch]), `${key}.${ch}`).toBe(true);
      }
    }
  });

  it('方块点阵的旧颜色已删', () => {
    expect(CSS).not.toMatch(/--traffic-bar-/);
  });
});

// ── 数据层(沿用;刻度改平方根)────────────────────────────────────────────

describe('traffic chart normalization', () => {
  it('keeps invalid and non-positive traffic at zero', () => {
    expect(normalizeTraffic(0)).toBe(0);
    expect(normalizeTraffic(-100)).toBe(0);
    expect(normalizeTraffic(Number.NaN)).toBe(0);
  });

  it('⭐ 平方根刻度 —— 标尺的 1/4 显示到一半高(对数下会到九成)', () => {
    const scale = 1024 * 1024;
    expect(normalizeTraffic(scale / 4, scale)).toBeCloseTo(0.5, 9);
    expect(normalizeTraffic(scale, scale)).toBe(1);
    expect(normalizeTraffic(scale / 2, scale)).toBeLessThan(0.75);
    const low = normalizeTraffic(1024, scale);
    expect(low).toBeGreaterThan(0);
    expect(normalizeTraffic(64 * 1024, scale)).toBeGreaterThan(low);
  });

  it('下限 256 KiB:涓流不会被撑成大浪', () => {
    expect(normalizeTraffic(2 * 1024, 1)).toBeLessThan(0.1);
  });
});

describe('traffic chart motion helpers', () => {
  it('uses a faster attack than release', () => {
    const rise = smoothTrafficEnergy(0, 1, 100);
    const released = 1 - smoothTrafficEnergy(1, 0, 100);

    expect(rise).toBeGreaterThan(released);
    expect(rise).toBeGreaterThan(0);
    expect(rise).toBeLessThan(1);
  });

  it('uses a continuous smoothstep envelope instead of a visible hard threshold', () => {
    expect(smoothstep(0.1, 0.9, 0)).toBe(0);
    expect(smoothstep(0.1, 0.9, 0.5)).toBeCloseTo(0.5);
    expect(smoothstep(0.1, 0.9, 1)).toBe(1);
    expect(smoothstep(0.1, 0.9, 0.41)).toBeLessThan(smoothstep(0.1, 0.9, 0.42));
  });

  it('snaps CSS coordinates to physical pixels at fractional display scales', () => {
    expect(snapToDevicePixel(10.24, 2)).toBe(10);
    expect(snapToDevicePixel(10.26, 2)).toBe(10.5);
    expect(snapToDevicePixel(9.6, 1.25) * 1.25).toBeCloseTo(12);
  });
});

describe('traffic layer opacity', () => {
  it('never hides the centre baseline — it is the card at rest, not part of the waves', () => {
    for (const state of /** @type {const} */ (['live', 'idle', 'stale', 'disconnected'])) {
      expect(resolveTrafficLayerAlphas(state).baseline).toBeGreaterThan(0);
    }
  });

  it('leaves idle at full brightness', () => {
    expect(resolveTrafficLayerAlphas('idle')).toEqual({ baseline: 1, waves: 1 });
    expect(resolveTrafficLayerAlphas('live')).toEqual({ baseline: 1, waves: 1 });
  });

  it('drops the waves but keeps a dimmed line when the transport is down', () => {
    const down = resolveTrafficLayerAlphas('disconnected');

    expect(down.waves).toBe(0);
    expect(down.baseline).toBeGreaterThan(0);
    expect(down.baseline).toBeLessThan(resolveTrafficLayerAlphas('idle').baseline);
  });

  it('keeps "quiet" and "down" visually distinct, which is the only cue separating them', () => {
    expect(resolveTrafficLayerAlphas('stale').baseline)
      .not.toBe(resolveTrafficLayerAlphas('disconnected').baseline);
  });

  it('dims stale waves rather than hiding them', () => {
    const stale = resolveTrafficLayerAlphas('stale');

    expect(stale.waves).toBeGreaterThan(0);
    expect(stale.waves).toBeLessThan(1);
    expect(stale.waves).toBe(stale.baseline);
  });
});

describe('traffic chart idle state', () => {
  it('reports idle only once the grace window has fully elapsed', () => {
    expect(isTrafficIdleAt(0, 10_000)).toBe(true);
    expect(isTrafficIdleAt(1000, 4999)).toBe(false);
    expect(isTrafficIdleAt(1000, 5000)).toBe(true);
  });

  it('keeps a stale deadline for low traffic and adds idle grace only above 256 B/s', () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(10_000);
      vi.advanceTimersByTime(1);
      clearTrafficHistory();
      updateTrafficData({
        up: '256 B/s',
        down: '0 B/s',
        raw: { up: 256, down: 0 },
        sampledAt: Date.now(),
        cadenceMs: 1000,
      });
      expect(vi.getTimerCount()).toBe(1);

      updateTrafficData({
        up: '257 B/s',
        down: '0 B/s',
        raw: { up: 257, down: 0 },
        sampledAt: Date.now(),
        cadenceMs: 1000,
      });
      expect(vi.getTimerCount()).toBe(2);
      clearTrafficHistory();
      expect(vi.getTimerCount()).toBe(0);

      updateTrafficData({
        up: '257 B/s',
        down: '0 B/s',
        raw: { up: 257, down: 0 },
        sampledAt: Date.now(),
        cadenceMs: 1000,
      });
      vi.advanceTimersByTime(4000);
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      cleanupChart();
      clearTrafficHistory();
      vi.useRealTimers();
    }
  });
});

describe('traffic chart history and scale', () => {
  it('retains one predecessor around the fixed time window and enforces a cap', () => {
    const points = [
      { up: 1, down: 1, time: 0 },
      { up: 2, down: 2, time: 10_000 },
      { up: 3, down: 3, time: 20_000 },
      { up: 4, down: 4, time: 30_000 },
      { up: 5, down: 5, time: 40_000 },
    ];

    expect(trimTrafficHistory(points, 40_000, 15_000).map((point) => point.time))
      .toEqual([20_000, 30_000, 40_000]);
    expect(trimTrafficHistory(points, 40_000, 100_000, 3).map((point) => point.time))
      .toEqual([20_000, 30_000, 40_000]);
  });

  it('uses one shared tier (from 256 KiB) and releases it slowly instead of normalizing channels independently', () => {
    expect(getTrafficScaleTier(64 * 1024)).toBe(256 * 1024);
    expect(getTrafficScaleTier(256 * 1024)).toBe(256 * 1024);
    expect(getTrafficScaleTier(257 * 1024)).toBe(512 * 1024);

    const raised = updateSharedTrafficScale(256 * 1024, 4 * 1024 * 1024, 100);
    expect(raised).toBe(4 * 1024 * 1024);

    const held = updateSharedTrafficScale(raised, 256 * 1024, 1000, false);
    expect(held).toBe(raised);

    const released = updateSharedTrafficScale(raised, 256 * 1024, 12_000, true);
    expect(released).toBeGreaterThan(256 * 1024);
    expect(released).toBeLessThan(raised);
  });

  it('derives stale state from cadence with a 2.5 second floor', () => {
    expect(isTrafficSampleStale(1000, 3499, 500)).toBe(false);
    expect(isTrafficSampleStale(1000, 3500, 500)).toBe(true);
    expect(isTrafficSampleStale(1000, 3999, 1200)).toBe(false);
    expect(isTrafficSampleStale(1000, 4000, 1200)).toBe(true);
    expect(isTrafficSampleStale(0, 10_000, 1000)).toBe(false);
  });

  it('clears stale values and deadlines whenever the transport is not connected', () => {
    vi.useFakeTimers();
    document.body.innerHTML = `
      <span id="speed-up-val"></span><span id="speed-up-unit"></span>
      <span id="speed-down-val"></span><span id="speed-down-unit"></span>
    `;
    /** @type {('connecting'|'reconnecting'|'disconnected')[]} */
    const nonConnectedStates = ['connecting', 'reconnecting', 'disconnected'];
    try {
      vi.setSystemTime(50_000);
      for (const state of nonConnectedStates) {
        updateTrafficData({
          up: '2.00 KB/s',
          down: '4.00 KB/s',
          raw: { up: 2048, down: 4096 },
          peak: { up: 4096, down: 8192 },
          sampledAt: Date.now(),
          cadenceMs: 500,
        });
        expect(document.getElementById('speed-down-val')?.textContent).toBe('4.00');
        expect(vi.getTimerCount()).toBeGreaterThan(0);

        setTrafficConnectionState(state);
        expect(document.getElementById('speed-up-val')?.textContent).toBe('0.00');
        expect(document.getElementById('speed-down-val')?.textContent).toBe('0.00');
        expect(vi.getTimerCount()).toBe(0);
      }
    } finally {
      clearTrafficHistory();
      document.body.innerHTML = '';
      vi.useRealTimers();
    }
  });
});

// ⭐ 帧循环的行为(假定时器 + 假画布):有流量时一秒最多画 30 帧,帧间不再每次屏幕刷新空转;
// 没有流量时只画一帧就停,之后每个样本最多补画一帧、波形不动。
describe('液态光波 · 帧循环', () => {
  /** @returns {{ paints: () => number, rafs: () => number, firstY: () => number }} */
  function mount() {
    document.body.innerHTML = '<div><canvas id="trafficChart"></canvas></div>';
    const canvas = /** @type {HTMLCanvasElement} */ (document.getElementById('trafficChart'));
    let paints = 0;
    let firstY = NaN;
    let pathPoints = 0;
    const noop = () => {};
    const gradient = { addColorStop: noop };
    const ctx = new Proxy({}, {
      get: (_t, key) => {
        if (key === 'clearRect') return () => { paints += 1; pathPoints = 0; };
        if (key === 'createLinearGradient') return () => gradient;
        // 记下每一帧第一条波的第一个采样点的纵坐标(波形动没动)
        if (key === 'lineTo') return (/** @type {number} */ _x, /** @type {number} */ y) => { pathPoints += 1; if (pathPoints === 1) firstY = y; };
        return noop;
      },
      set: () => true,
    });
    canvas.getContext = /** @type {any} */ (() => ctx);
    canvas.getBoundingClientRect = /** @type {any} */ (() => ({ width: 240, height: 80, top: 0, left: 0, right: 240, bottom: 80, x: 0, y: 0 }));
    canvas.getClientRects = /** @type {any} */ (() => [{}]);
    let rafs = 0;
    const raf = globalThis.requestAnimationFrame;
    vi.stubGlobal('requestAnimationFrame', (/** @type {FrameRequestCallback} */ cb) => { rafs += 1; return raf(cb); });
    vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
    initChart();
    // 尺寸防抖(100ms)+ 启动时的配色渐变(400ms)走完,再开始数
    vi.advanceTimersByTime(600);
    return { paints: () => paints, rafs: () => rafs, firstY: () => firstY };
  }

  /** @param {number} bps */
  const sample = (bps) => updateTrafficData({
    up: '0 B/s', down: '0 B/s', raw: { up: bps, down: bps }, sampledAt: Date.now(), cadenceMs: 1000,
  });

  it('⭐ 有流量:一秒最多 30 帧,请求帧的次数不超过画的次数(帧间用定时器等,不空转)', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'requestAnimationFrame', 'cancelAnimationFrame', 'performance', 'Date'] });
    try {
      const m = mount();
      sample(2_000_000);
      const p0 = m.paints();
      const r0 = m.rafs();
      // 样本随时可能来(推送 / 流的节奏与画帧不同步):每 100ms 一个,也不能多要帧
      for (let i = 0; i < 10; i++) {
        vi.advanceTimersByTime(100);
        sample(2_000_000);
      }
      const painted = m.paints() - p0;
      const requested = m.rafs() - r0;
      expect(painted).toBeGreaterThanOrEqual(20);
      expect(painted).toBeLessThanOrEqual(31);
      expect(requested).toBeLessThanOrEqual(painted + 2);
    } finally {
      cleanupChart();
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });

  it('⭐ 没有流量:画一帧就停;之后每个样本最多补一帧,波形不动', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'requestAnimationFrame', 'cancelAnimationFrame', 'performance', 'Date'] });
    try {
      const m = mount();
      clearTrafficHistory();
      vi.advanceTimersByTime(100);
      const p0 = m.paints();
      const y0 = m.firstY();
      expect(p0).toBeGreaterThan(0);
      vi.advanceTimersByTime(1000);
      expect(m.paints() - p0).toBe(0);
      for (let i = 0; i < 3; i++) {
        sample(0);
        vi.advanceTimersByTime(1000);
      }
      expect(m.paints() - p0).toBeLessThanOrEqual(3);
      expect(m.firstY()).toBeCloseTo(y0, 6);
    } finally {
      cleanupChart();
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });
});

// ⭐ 侧栏「连接详情」图标的动画只改外层 svg 的 transform / opacity(「只动外层」)
// (合成器处理);不再动 SVG 线条偏移 / 子元素。⛔ 回写对照:恢复 stroke-dashoffset 动画 ⇒ 红。
describe('侧栏连接图标只动外层', () => {
  const HTML = readFileSync(join(HERE, '..', 'index.html'), 'utf8');

  it('圆点在各自的外层 svg 上动;连线不再有动画类', () => {
    const at = HTML.indexOf('data-nav="connections"');
    const button = HTML.slice(at, HTML.indexOf('</button>', at));
    expect(button).toContain('class="conn-nav-icon"');
    expect((button.match(/<svg class="conn-nav-dot conn-dot-[12] w-5 h-5"/g) || []).length).toBe(2);
    expect(button).not.toMatch(/conn-line-dash|conn-pulse-dot/);
  });

  it('关键帧只改 transform / opacity;没有 stroke-dashoffset 动画;不在本页时暂停、减少动态效果时不动', () => {
    const m = CSS.match(/@keyframes conn-dot-travel \{([\s\S]*?)\n\}/);
    expect(m, '关键帧不见了').not.toBeNull();
    const props = [...(m?.[1] || '').matchAll(/([a-z-]+)\s*:/g)].map((x) => x[1]);
    expect(props.length).toBeGreaterThan(0);
    expect([...new Set(props)].sort()).toEqual(['opacity', 'transform']);
    expect(CSS).not.toMatch(/stroke-dashoffset/);
    expect(CSS).toMatch(/\[data-nav="connections"\]:not\(\[aria-current="page"\]\) \.conn-nav-dot \{\s*animation-play-state: paused;/);
    expect(CSS).toMatch(/prefers-reduced-motion: reduce\) \{\s*\.conn-nav-dot \{ animation: none; \}/);
  });
});
