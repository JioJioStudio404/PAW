// @ts-check
import { setWsBaseUrl, setWsSecret } from './websocket.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { apiLogger } from './utils/logger.js';
import { Bus, Events } from './ui/events.js';
// 断流原语只在本文件有一份实现，所以台账记在这里 —— 13 个全关调用方和 8 个
// 重启调用方一个都不用改，也就不存在「漏接一个调用点导致台账不完整」这种失效方式。
import { recordCleanup, recordRestart } from './utils/disconnect-ledger.js';
import { isInternalName } from './utils/internal-names.js';

// ═══════════════════════════════════════════════════════════════════════════════
//  Internal state (declared early — used by apiFetch below)
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * @type {string} mihomo RESTful API 基地址。
 *
 * 这只是启动兜底值,正常路径下 `setBaseUrl()` 会用实际装配出来的端口覆盖它。
 * ⛔ **不要改回 9090** —— 那是 CFW 的默认端口,一旦端口解析失败,这个兜底值会让我们
 * 静默打到用户的另一个客户端的核上。必须与 `core_process.rs` 的 `DEFAULT_API_PORT` 保持一致。
 *
 */
let BASE_URL = 'http://127.0.0.1:9099';

/** 运行时状态（sealed，防止意外扩展） */
const _state = Object.seal({ secret: '' });

/** @type {boolean} 内核是否可达（连接未被拒绝） */
let _coreReachable = true;

/** @type {boolean} 是否已输出过一次连接拒绝日志（避免重复报错） */
let _connectionRefusedLogged = false;

// ── Core-comms mode (Docs/客户端/63 现状定稿 · 65 P2.1/P2.2 · B3) ──────────
// 'sidecar' (default): talk to a GUI-spawned mihomo over HTTP 127.0.0.1:{port} + secret.
// 'service': the Windows service owns the core (spawned as SYSTEM, so TUN comes up
//   without per-launch UAC). The GUI reaches the core API through the authenticated
//   service IPC whitelist (COMMANDS.SERVICE.DATA_PLANE → svc_data_plane → B3): every
//   endpoint maps to a closed DataPlaneOp and write /configs is structurally rejected,
//   so the kernel pipe stays SYSTEM+Admins-only (LPE vector ① closed). No secret ever
//   reaches the GUI. restartCore() flips the mode based on CoreStartResult.api_mode.
/** @type {'sidecar'|'service'} */
let _apiMode = 'sidecar';

// ═══════════════════════════════════════════════════════════════════════════════
//  ApiError — 统一错误类型
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * REST API 统一错误类。
 * 所有 apiFetch 及上层业务函数在遇到异常时均抛出此类型，
 * 方便调用方按 `instanceof ApiError` 做统一拦截。
 *
 * @example
 * try {
 *   const cfg = await getConfig();
 * } catch (e) {
 *   if (e instanceof ApiError) console.warn(e.status, e.endpoint);
 * }
 */
export class ApiError extends Error {
  /**
   * @param {string}  message   - 人类可读的错误描述
   * @param {object}  [opts]
   * @param {number}  [opts.status]    - HTTP 状态码（若有）
   * @param {string}  [opts.endpoint]  - 请求的 API 路径
   * @param {Error}   [opts.cause]     - 原始异常
   * @param {string}  [opts.code]      - 稳定错误码（如 'service-outdated'），供 UI 分流（②）
   */
  constructor(message, { status, endpoint, cause, code } = {}) {
    super(message);
    this.name = 'ApiError';
    this.status = status ?? null;
    this.endpoint = endpoint ?? null;
    this.cause = cause ?? null;
    this.code = code ?? null;
  }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  apiFetch — 带超时的 fetch 封装
// ═══════════════════════════════════════════════════════════════════════════════

/** @type {number} 默认超时 10 s */
const DEFAULT_TIMEOUT = 10_000;
let _serviceDelaySeq = 0;
const DIAGNOSTIC_CACHE_TTL_MS = 45_000;
const DIAGNOSTIC_STALE_MS = 5 * 60_000;
const DIAGNOSTIC_SCHEMA = 1;
/**
 * ⭐ **全仓唯一的测速地址。**
 *
 * 曾经有三级回退(订阅 `cfw-latency-url` → 用户设置 → 内置)。删掉的理由不是"用不上",
 * 是**它有一半是假的**:服务模式下 SYSTEM 服务把 URL 钉死在自己进程里(反 SSRF),
 * 前端传什么都被丢弃 —— 而 TUN 开是默认形态。⇒ 那是一个会骗人的开关。
 *
 * 现在只有这一个常量,**分叉在结构上写不出来**。
 */
const FIXED_PROBE_URL = 'http://cp.cloudflare.com/generate_204';
const SAFE_PROBES = Object.freeze([
  Object.freeze({ id: 'cloudflare_204', url: FIXED_PROBE_URL }),
  Object.freeze({ id: 'gstatic_204', url: 'http://connectivitycheck.gstatic.com/generate_204' }),
]);
/**
 * **展示用测量只打一条探针。**
 *
 * 列表上的延迟数字要能**排序**，这要求每个数字是同一个量。两条探针打两个不同目的地，
 * 聚合出来的既不是任一次真实测量（2 个样本时 `median` 走偶数分支 = 算术平均），
 * 也不与只测到一条的节点可比 —— cloudflare 80ms / gstatic 400ms 会显示 240ms。
 *
 * 所以「测速」和「诊断」用不同的探针集，由 `diagnoseProxy` 的 `probeSet` 选：
 *   - `'display'`（批量测速 / smart 后台）→ 1 条 1 采样 ⇒ `median` 走奇数分支，返回原值。
 *   - `'all'`（默认，单卡 ping）→ 全集 + 多采样，产出抖动/成功率；用户主动排查时才付这个代价。
 *
 * ⛔ **是语义标志，不是让调用方传探针 id。** 调用方一旦要 `import { DISPLAY_PROBE_IDS }`，
 * 每个用 `vi.mock('api.js', factory)` 做**部分**替身的测试都会因为「mock 上没有这个导出」
 * 而整片报错 —— 本仓已经踩过两次（`getAppliedRuntimeGeneration` 一次，这里一次）。
 * 探针集是 api.js 的内部知识，别泄出去。
 *
 * ⛔ 也不要把 `'display'` 改回两条来「兜底」。每次测速都多打一条，是拿全列表的可比性
 * 去换一个很窄的场景。
 *
 * ⚠ 这里原本写着「正解是**换测速地址**（设置 → 测速地址，三级回退）」——
 * 而那个设置和那套三级回退，在**同一个文件上方 30 行**的 H-1 里已经删干净了
 * （`ui/latency-settings.js` 也明写「测速地址不再可配」）。
 * ⭐ 一条指向**不存在的设置**的注释比没有注释更贵：它让读的人去找一个找不到的旋钮。
 * 现在的诚实答案是：**没有这个旋钮**，主地址出不去的节点就如实显示为失败。
 */
const DISPLAY_PROBE_IDS = Object.freeze(['cloudflare_204']);
const diagnosticCache = new Map();

export function clearDiagnosticCache() {
  diagnosticCache.clear();
}

/**
 * `failure`:这一发**为什么**失败 —— 与导入节点页同一套 {@link classifyDelayFailure} 分类,
 * 成功为 `null`。列表上那几个字读它;`outcome` 是诊断悬停的原有口径,不动。
 * @typedef {{probeId:string,outcome:string,failure:DelayFailure|null,phase:string,elapsedMs:number|null,startedAt:number,completedAt:number}} DiagnosticSample
 */

function nextServiceDelayId() {
  _serviceDelaySeq += 1;
  return `delay-${Date.now()}-${_serviceDelaySeq}`;
}

/**
 * @param {string} endpoint
 * @param {number} timeout
 * @param {AbortSignal|undefined} signal
 * @param {(cmd:string,args?:any)=>Promise<any>} [invokeFn]
 * @param {'default'|'cloudflare_204'|'gstatic_204'|'provider_healthcheck'} [policy]
 */
export async function serviceDelayFetch(endpoint, timeout, signal, invokeFn = invoke, policy = 'default') {
  const bare = endpoint.split('?')[0];
  const match = /^\/proxies\/(.+)\/delay$/.exec(bare)
    || /^\/providers\/proxies\/(.+)\/healthcheck$/.exec(bare);
  if (!match) return null;
  // ⭐ **探测 deadline 取自 endpoint 的 `timeout=`,不是入参。**
  //
  // 入参那个 `timeout` 是 `apiFetch` 的**传输**超时,按设计比探测 deadline 宽
  // (`testProxyDetailed` 传的是 `customTimeout + 2000`)。把它当 deadline 用,导入节点页在服务
  // 模式下就是 12s、代理页是 10s —— 同一个"超时"设置在两页判定不同,足以改变通断结论。
  // 两个调用方都已经把 `timeout=${…}` 写在 URL 里,所以从这里取 ⇒ 两页**按构造相同**,
  // 而不是"碰巧相同"。取不到才回落入参(providers healthcheck 那条没有这个参数)。
  const fromQuery = Number(new URLSearchParams(endpoint.split('?')[1] || '').get('timeout'));
  const deadlineMs = Number.isFinite(fromQuery) && fromQuery > 0 ? fromQuery : timeout;
  const requestId = nextServiceDelayId();
  const name = decodeURIComponent(match[1]);
  if (signal?.aborted) {
    throw new ApiError(`Request cancelled: ${endpoint}`, {
      endpoint,
      code: 'cancelled',
      cause: new DOMException('Aborted', 'AbortError'),
    });
  }
  let aborted = false;
  const onAbort = () => {
    aborted = true;
    void invokeFn(COMMANDS.SERVICE.CANCEL_DELAY, { requestId }).catch(() => {});
  };
  signal?.addEventListener('abort', onAbort, { once: true });
  try {
    const report = await invokeFn(COMMANDS.SERVICE.DELAY_TEST, {
      requestId,
      name,
      deadlineMs,
      policy,
    });
    const outcome = String(report?.outcome || 'unknown');
    if (aborted || outcome === 'cancelled') {
      throw new ApiError(`Request cancelled: ${endpoint}`, {
        endpoint,
        code: 'cancelled',
        cause: new DOMException('Aborted', 'AbortError'),
      });
    }
    if (outcome === 'success' && typeof report?.elapsedMs === 'number') {
      return wrapDataPlaneResponse(JSON.stringify({ delay: report.elapsedMs }));
    }
    throw new ApiError(`Delay test failed: ${outcome}`, {
      endpoint,
      code: `delay-${outcome}`,
    });
  } finally {
    signal?.removeEventListener('abort', onAbort);
  }
}

/** @param {string} outcome @returns {string} */
function diagnosticPhase(outcome) {
  if (outcome === 'core_unavailable') return 'core';
  if (outcome === 'ipc_error') return 'ipc';
  if (outcome === 'probe_failed') return 'probe_http';
  if (outcome === 'deadline') return 'scheduling';
  return 'unknown';
}

/**
 * @param {string} target
 * @param {{id:'cloudflare_204'|'gstatic_204'|'provider_healthcheck',url:string}} probe
 * @param {number} timeout
 * @param {AbortSignal|undefined} signal
 * @param {string|undefined} provider
 * @returns {Promise<DiagnosticSample>}
 */
async function runDiagnosticProbe(target, probe, timeout, signal, provider) {
  const startedAt = Date.now();
  try {
    let response;
    if (provider) {
      const endpoint = `/providers/proxies/${encodeURIComponent(provider)}/healthcheck`;
      response = _apiMode === 'service'
        ? await serviceDelayFetch(endpoint, timeout, signal, invoke, 'provider_healthcheck')
        : await apiFetch(endpoint, { signal, timeout });
    } else {
      const endpoint = `/proxies/${encodeURIComponent(target)}/delay?timeout=${timeout}&url=${encodeURIComponent(probe.url)}`;
      response = _apiMode === 'service'
        ? await serviceDelayFetch(endpoint, timeout, signal, invoke, probe.id)
        : await apiFetch(endpoint, { signal, timeout });
    }
    if (!response) throw new ApiError('Unsupported diagnostic endpoint');
    const payload = provider ? {} : await response.json();
    const elapsedMs = provider
      ? Date.now() - startedAt
      : (typeof payload.delay === 'number' ? payload.delay : null);
    return {
      probeId: provider ? 'provider_healthcheck' : probe.id,
      outcome: elapsedMs == null ? 'probe_failed' : 'success',
      failure: elapsedMs == null ? 'probe_failed' : null,
      phase: elapsedMs == null ? 'probe_http' : 'unknown',
      elapsedMs,
      startedAt,
      completedAt: Date.now(),
    };
  } catch (error) {
    const code = error instanceof ApiError ? String(error.code || '') : '';
    const outcome = error instanceof ApiError && error.cause?.name === 'AbortError'
      ? 'cancelled'
      : code.startsWith('delay-')
        ? code.slice('delay-'.length)
        : error instanceof ApiError && error.status != null
          ? 'probe_failed'
          : !_coreReachable
            ? 'core_unavailable'
            : 'unknown';
    return {
      probeId: provider ? 'provider_healthcheck' : probe.id,
      outcome,
      // ⭐ 列表上显示的分类。sidecar 下 504 与 503 在 `outcome` 里都是 `probe_failed`,
      // 而传输超时与测速超时同长、两者赛跑时 `outcome` 还会是 `cancelled` —— 所以另算一份:
      // 取消只看**调用方信号**,传输计时器到点归「超时」(见 classifyDelayFailure)。
      failure: classifyDelayFailure(error, { callerCancelled: Boolean(signal?.aborted), localTimedOut: false }),
      phase: diagnosticPhase(outcome),
      elapsedMs: null,
      startedAt,
      completedAt: Date.now(),
    };
  }
}

/** @param {number[]} values @returns {number|null} */
function median(values) {
  if (!values.length) return null;
  const sorted = [...values].sort((left, right) => left - right);
  const middle = Math.floor(sorted.length / 2);
  return sorted.length % 2
    ? sorted[middle]
    : Math.round((sorted[middle - 1] + sorted[middle]) / 2);
}

/**
 * Deterministic aggregation used by service/sidecar/provider diagnostics.
 * @param {DiagnosticSample[]} samples
 * @param {number|null} [baselineMs]
 */
export function aggregateDiagnosticSamples(samples, baselineMs = null) {
  /** @type {number[]} */
  const successes = [];
  for (const sample of samples) {
    if (sample.outcome === 'success' && typeof sample.elapsedMs === 'number') {
      successes.push(sample.elapsedMs);
    }
  }
  const medianMs = median(successes);
  const jitterMs = successes.length > 1 ? Math.max(...successes) - Math.min(...successes) : 0;
  return {
    outcome: successes.length === samples.length
      ? 'success'
      : successes.length > 0
        ? 'partial'
        : (samples.find((sample) => sample.outcome !== 'success')?.outcome || 'unknown'),
    sampleCount: samples.length,
    successCount: successes.length,
    reachability: samples.length ? successes.length / samples.length : 0,
    medianMs,
    jitterMs: medianMs == null ? null : jitterMs,
    baselineMs,
    proxyDeltaMs: medianMs != null && baselineMs != null ? medianMs - baselineMs : null,
  };
}

/**
 * Rich, provider-neutral latency diagnosis. Cache contains successful/partial measurements only.
 *
 * Two new options, both **opt-in**; omitting them keeps the earlier behavior
 * byte-for-byte (the diagnostic primitive is unchanged, only its *callers* changed口径):
 *   - `probeSet`  `'display'` = one probe (a comparable, sortable number); `'all'` (default) = the
 *                 full diagnostic set. A semantic flag on purpose — see `DISPLAY_PROBE_IDS`.
 *   - `url`       override the probe URL. **Sidecar only** — in service mode the URL is pinned
 *                 service-side (anti-SSRF, `crates/service/src/core_api.rs`), so this is ignored
 *                 there by construction, not by a check here.
 *
 * @param {string} target
 * @param {{signal?:AbortSignal,timeout?:number,force?:boolean,allowStale?:boolean,includeBaseline?:boolean,provider?:string,samplesPerProbe?:number,probeSet?:'display'|'all',url?:string}} [options]
 * @param {(target:string,probe:{id:'cloudflare_204'|'gstatic_204'|'provider_healthcheck',url:string},timeout:number,signal:AbortSignal|undefined,provider:string|undefined)=>Promise<any>} [probeRunner]
 */
export async function diagnoseProxy(target, options = {}, probeRunner = runDiagnosticProbe) {
  const timeout = Math.max(500, Math.min(Number(options.timeout) || DEFAULT_TIMEOUT, 30_000));
  const provider = typeof options.provider === 'string' && options.provider ? options.provider : undefined;
  // An unknown probeSet must not leave zero probes (that would silently report every node as
  // unreachable), so anything other than 'display' means the full set.
  const selected = options.probeSet === 'display'
    ? SAFE_PROBES.filter((probe) => DISPLAY_PROBE_IDS.includes(probe.id))
    : SAFE_PROBES;
  const base = selected.length ? selected : SAFE_PROBES;
  // ⛔ 曾经有一个 `options.url` 覆写 —— 已删除。测速地址不再可配,
  // 探针只用 `SAFE_PROBES` 里产品自带的那两条,两页按构造打同一个站。
  const probes = provider ? [Object.freeze({ id: 'provider_healthcheck', url: '' })] : base;
  const samplesPerProbe = Math.max(1, Math.min(Math.trunc(Number(options.samplesPerProbe) || 2), 3));
  const key = JSON.stringify([
    DIAGNOSTIC_SCHEMA,
    target,
    provider || '',
    _apiMode,
    samplesPerProbe,
    // 探针 id 已经蕴含了地址(每个探针的 url 是常量) ——
    // 曾经这里还带一个 `overrideUrl`,因为同一个节点打不同地址是不同的量,不能共用缓存槽。
    // 现在地址不可配了,id 就是完整身份。
    probes.map((probe) => probe.id),
  ]);
  const cached = diagnosticCache.get(key);
  const ageMs = cached ? Date.now() - cached.measuredAt : Number.POSITIVE_INFINITY;
  if (!options.force && cached && ageMs <= DIAGNOSTIC_CACHE_TTL_MS) {
    return { ...structuredClone(cached.result), cache: 'hit', freshness: 'fresh', ageMs };
  }
  if (!options.force && options.allowStale && cached && ageMs <= DIAGNOSTIC_STALE_MS) {
    return { ...structuredClone(cached.result), cache: 'hit', freshness: 'stale', ageMs };
  }
  const startedAt = Date.now();
  const samples = await Promise.all(probes.flatMap((probe) =>
    Array.from({ length: samplesPerProbe }, () =>
      probeRunner(target, probe, timeout, options.signal, provider))));
  let baselineMs = null;
  if (!provider && options.includeBaseline !== false && !options.signal?.aborted) {
    const baselineSamples = await Promise.all(probes.flatMap((probe) =>
      Array.from({ length: samplesPerProbe }, () =>
        probeRunner('DIRECT', probe, timeout, options.signal, undefined))));
    baselineMs = aggregateDiagnosticSamples(baselineSamples).medianMs;
  }
  const aggregate = aggregateDiagnosticSamples(samples, baselineMs);
  const result = {
    schemaVersion: DIAGNOSTIC_SCHEMA,
    target,
    source: provider ? 'provider' : _apiMode,
    provider: provider || null,
    startedAt,
    completedAt: Date.now(),
    samples,
    ...aggregate,
    cache: 'miss',
    freshness: 'fresh',
    ageMs: 0,
  };
  if (aggregate.successCount > 0 && !options.signal?.aborted) {
    diagnosticCache.set(key, { measuredAt: Date.now(), result: structuredClone(result) });
  }
  return result;
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Service-mode routing (P2.3) — pure op mapping + Response-like wrapper
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * Set the core-comms mode. Called by lifecycle after probing the service (P2.4).
 * Any value other than `'service'` is treated as `'sidecar'` (fail-safe default).
 * @param {'sidecar'|'service'} mode
 */
export function setApiMode(mode) {
  _apiMode = mode === 'service' ? 'service' : 'sidecar';
}

/** @returns {'sidecar'|'service'} current core-comms mode */
export function getApiMode() {
  return _apiMode;
}

/**
 * Wrap a B3 service-IPC data-plane reply (a raw JSON string, or '' for ack ops) into the
 * same minimal Response-like object callers already expect. The service interprets HTTP
 * status internally and throws on failure, so a returned value is always a 2xx success.
 * @param {string} json
 * @returns {{ok:boolean,status:number,json:()=>Promise<any>,text:()=>Promise<string>}}
 */
export function wrapDataPlaneResponse(json) {
  const body = typeof json === 'string' ? json : '';
  return {
    ok: true,
    status: 200,
    json: async () => (body.length ? JSON.parse(body) : {}),
    text: async () => body,
  };
}

/**
 * Translate a data-plane HTTP (method, path) to a B3 `DataPlaneOp` (`{kind,...}`). Throws
 * {@link ApiError} for anything the service whitelist does not expose — notably WRITE
 * `/configs`, which is the direct-pipe privilege-escalation surface the service mode structurally forbids.
 * @param {string} method
 * @param {string} path   - endpoint incl. optional query string
 * @param {string|null} bodyStr
 * @returns {{kind:string,[k:string]:any}}
 */
export function pathToDataPlaneOp(method, path, bodyStr) {
  const bare = path.split('?')[0];
  if (method === 'GET') {
    if (bare === '/proxies') return { kind: 'GetProxies' };
    if (bare === '/connections') return { kind: 'GetConnections' };
    if (bare === '/rules') return { kind: 'GetRules' };
    if (bare === '/providers/proxies') return { kind: 'GetProviders' };
    if (bare === '/configs') return { kind: 'GetConfig' };
    const delay = /^\/proxies\/(.+)\/delay$/.exec(bare);
    if (delay) {
      throw new ApiError('service delay requests must use the proto3 delay lane', {
        endpoint: path,
        code: 'delay-lane-required',
      });
    }
  }
  if (method === 'PUT') {
    const sw = /^\/proxies\/([^/]+)$/.exec(bare);
    if (sw) {
      let name = '';
      try {
        name = JSON.parse(bodyStr || '{}')?.name ?? '';
      } catch {
        name = '';
      }
      return { kind: 'SwitchProxy', group: decodeURIComponent(sw[1]), name: String(name) };
    }
  }
  if (method === 'DELETE') {
    // 单连接关闭。两种模式在这里汇合成同一个语义 —— sidecar 走 mihomo 的
    // `/connections/{id}` 路由，service 走 `CloseConnection` op，**没有第三种写法**。
    const one = /^\/connections\/(.+)$/.exec(bare);
    if (one) return { kind: 'CloseConnection', id: decodeURIComponent(one[1]) };
    if (bare === '/connections') return { kind: 'CloseAllConnections' };
  }
  // Write /configs is the user→SYSTEM LPE surface; the B3 op set cannot express it. Reject
  // at the JS boundary too so a service-mode caller fails fast with a clear reason.
  if (bare === '/configs' && (method === 'PATCH' || method === 'PUT')) {
    throw new ApiError('service mode forbids writing /configs', { endpoint: path });
  }
  throw new ApiError(`unmapped service data-plane endpoint: ${method} ${path}`, { endpoint: path });
}

/**
 * Run a data-plane request over the authenticated service IPC (service mode). Returns the
 * op's JSON string (read ops) or '' (ack ops).
 *
 * ⛔ **这里不再有 `DELETE /connections {ids}` 的展开分支。**
 * 它原本把 `{"ids":[…]}` 扇出成 N 个 `CloseConnection` op —— 于是同一段调用代码在 service 下
 * 定向关闭、在 sidecar 下命中全关路由，**两种模式行为相反且都不报错**。带 body 的根路径
 * DELETE 现在由 {@link apiFetch} 的上游守卫拒绝（挡在分流之前，两种模式一视同仁），
 * 单关唯一入口是 {@link closeConnectionById}，映射交给 {@link pathToDataPlaneOp}。
 *
 * @param {string} method
 * @param {string} path
 * @param {string|null} bodyStr
 * @returns {Promise<string>}
 */
async function serviceDataPlane(method, path, bodyStr) {
  const op = pathToDataPlaneOp(method, path, bodyStr);
  return invoke(COMMANDS.SERVICE.DATA_PLANE, { op });
}

/**
 * 直连探测核的一次请求。故意与 `apiFetch` 的主体分开：
 * 探测核**没有**模式分流、**没有**可达性状态机、**没有**断流守卫可言 —— 它是个量具，
 * 不是运行时。把这些混进同一段代码只会让两边都难读，且迟早有人把主核的状态写坏。
 *
 * @param {{baseUrl: string, secret: string}} origin
 * @param {string} endpoint
 * @param {{headers?: Record<string,string>, timeout?: number, signal?: AbortSignal, method?: string, body?: any}} init
 * @returns {Promise<Response>}
 */
async function probeFetch(origin, endpoint, init = {}) {
  const { timeout = DEFAULT_TIMEOUT, signal: externalSignal, headers, ...rest } = init;
  const safeTimeout = Math.max(1000, Math.min(timeout, 300000));
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), safeTimeout);
  if (externalSignal?.aborted) {
    clearTimeout(timer);
    throw new ApiError(`Request cancelled: ${endpoint}`, { endpoint, cause: new DOMException('Aborted', 'AbortError') });
  }
  const onExternalAbort = () => controller.abort();
  externalSignal?.addEventListener('abort', onExternalAbort, { once: true });
  try {
    const res = await fetch(`${origin.baseUrl}${endpoint}`, {
      ...rest,
      signal: controller.signal,
      headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${origin.secret}`, ...headers },
    });
    if (!res.ok) throw new ApiError(`HTTP ${res.status}: ${res.statusText}`, { status: res.status, endpoint });
    return res;
  } catch (err) {
    if (err instanceof ApiError) throw err;
    const error = /** @type {Error} */ (err);
    throw new ApiError(
      error.name === 'AbortError' ? `Probe timeout (${timeout}ms): ${endpoint}` : `Probe request failed: ${endpoint}`,
      { endpoint, cause: error },
    );
  } finally {
    clearTimeout(timer);
    externalSignal?.removeEventListener('abort', onExternalAbort);
  }
}

/**
 * 对原生 fetch 的封装，自动注入请求头、超时控制与错误归一化。
 *
 * - 自动携带 `Authorization`（若已设置 secret）
 * - 默认 10 s 超时，可通过 `timeout` 选项覆盖
 * - HTTP 非 2xx 响应统一抛出 {@link ApiError}
 * - 网络异常 / 超时同样抛出 {@link ApiError}
 *
 * @param {string} endpoint  - 相对于 BASE_URL 的路径，如 `/proxies`
 * @param {RequestInit & { timeout?: number, origin?: {baseUrl: string, secret: string} }} [init] -
 *   `origin`把这次请求指向**探测核**：绕开模式分流、不参与主核可达性判定。
 * @returns {Promise<Response>}
 * @throws {ApiError}
 */
async function apiFetch(endpoint, init = {}) {
  const { timeout = DEFAULT_TIMEOUT, signal: externalSignal, headers, origin, ...rest } = init;

  // ⛔ 双模式守卫，必须在分流之前。
  //
  // mihomo 的路由表里 `DELETE /connections` 就是「关闭全部」,请求体被无视;单条是
  // `DELETE /connections/{id}`。而 service 分支曾经把同一个带 body 的请求翻译成 N 个定向
  // 关闭 —— 于是**同一段调用代码在两种模式下行为相反,而且两边都不报错**。
  //
  // 守卫放在这里而不是只放在 service 分支:放下面就只挡得住碰巧正确的那一边,真正会静默
  // 全断的 sidecar 反而畅通无阻。这是那条教训的同一形状 ——「在一处解决了、旁边
  // 一处假设它不会发生」。要挡就挡在两条路的**上游**。
  if ((rest.method || 'GET').toUpperCase() === 'DELETE'
      && endpoint.split('?')[0] === '/connections'
      && rest.body) {
    throw new ApiError(
      'DELETE /connections must not carry a body — it means CLOSE ALL in mihomo. Use closeConnectionById() (甲-1)',
      { endpoint },
    );
  }

  // ⭐ 探测面。`origin` 指向**探测核**(GUI 自己起的临时进程,零 inbound、
  // 无 TUN、与主核零共享状态),所以这条路必须**绕开模式分流**:即便当前是服务模式,
  // 探测核也是我们自己的 HTTP 端点。这正是「测速不再受控制面形态影响」的落点。
  //
  // ⚠ 它同样**不参与 `_coreReachable` 的判定** —— 那个标志说的是**主核**的死活。
  // 探测核连不上只意味着这次测速失败,把它算进主核可达性会让 UI 报一个不存在的故障。
  if (origin) {
    return probeFetch(origin, endpoint, {
      ...rest,
      headers: /** @type {Record<string,string>|undefined} */ (headers),
      timeout,
      signal: externalSignal ?? undefined,
    });
  }

  // Service mode: the SYSTEM core is reached ONLY through the
  // authenticated service IPC whitelist — every data-plane endpoint is mapped to a
  // closed DataPlaneOp, and write /configs is structurally rejected (LPE vector ①).
  // Error semantics mirror the fetch path (throw ApiError on failure) so callers behave
  // identically to sidecar mode.
  if (_apiMode === 'service') {
    const delayResponse = await serviceDelayFetch(endpoint, timeout, externalSignal || undefined);
    if (delayResponse) return /** @type {any} */ (delayResponse);
    let json;
    try {
      json = await serviceDataPlane(
        (rest.method || 'GET').toUpperCase(),
        endpoint,
        typeof rest.body === 'string' ? rest.body : null,
      );
    } catch (err) {
      // A boundary rejection (e.g. write /configs, unmapped endpoint) is a caller error —
      // surface it verbatim rather than masking it as "core unreachable".
      if (err instanceof ApiError) throw err;
      // ②: a stale/incompatible SYSTEM service reports a stable `service-outdated:` prefix
      // (proto major mismatch). Tag the ApiError with a code so the UI guides a service reinstall
      // instead of an endless "core unreachable / restarting" spinner. It is NOT unreachable.
      const outdated = String(err).includes('service-outdated');
      if (!outdated) {
        // Otherwise the service IPC round-trip failed == core unreachable.
        _coreReachable = false;
        if (!_connectionRefusedLogged) {
          _connectionRefusedLogged = true;
          apiLogger.warn(`core unreachable: ${endpoint}`);
        }
      }
      throw new ApiError(`Core service request failed: ${endpoint}`, {
        endpoint,
        code: outdated ? 'service-outdated' : undefined,
        cause: /** @type {Error} */ (err),
      });
    }
    // The service already interpreted HTTP status and threw on failure; a returned value
    // is a 2xx success (ack ops yield '').
    if (!_coreReachable) {
      _coreReachable = true;
      _connectionRefusedLogged = false;
      apiLogger.info('core connection restored');
    }
    return /** @type {any} */ (wrapDataPlaneResponse(json));
  }

  const safeTimeout = Math.max(1000, Math.min(timeout, 300000));

  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), safeTimeout);

  // 外部信号（如 testProxyDetailed 的全局中止）与内部超时联动
  if (externalSignal?.aborted) {
    clearTimeout(timer);
    throw new ApiError(`Request cancelled: ${endpoint}`, { endpoint, cause: new DOMException('Aborted', 'AbortError') });
  }
  const onExternalAbort = () => controller.abort();
  externalSignal?.addEventListener('abort', onExternalAbort, { once: true });

  try {
    const res = await fetch(`${BASE_URL}${endpoint}`, {
      ...rest,
      signal: controller.signal,
      headers: { ...getHeaders(), ...headers },
    });

    if (!res.ok) {
      throw new ApiError(`HTTP ${res.status}: ${res.statusText}`, {
        status: res.status,
        endpoint,
      });
    }

    // 请求成功 — 标记内核可达
    if (!_coreReachable) {
      _coreReachable = true;
      _connectionRefusedLogged = false;
      apiLogger.info('core connection restored');
    }

    return res;
  } catch (err) {
    if (err instanceof ApiError) throw err;

    const error = /** @type {Error} */ (err);
    const isAbort = error.name === 'AbortError';

    // 检测连接被拒绝（内核未运行）
    const isConnectionRefused = !isAbort && isConnectionRefusedError(error);

    if (isConnectionRefused) {
      _coreReachable = false;
      // 只在首次连接拒绝时输出 warn，后续降级为 debug
      if (!_connectionRefusedLogged) {
        _connectionRefusedLogged = true;
        apiLogger.warn(`core unreachable: ${endpoint}`);
      } else {
        apiLogger.debug(`core unreachable: ${endpoint}`);
      }
    }

    throw new ApiError(
      isAbort ? `Request timeout (${timeout}ms): ${endpoint}` : `Network request failed: ${endpoint}`,
      { endpoint, cause: error },
    );
  } finally {
    clearTimeout(timer);
    externalSignal?.removeEventListener('abort', onExternalAbort);
  }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Tauri IPC bridge (withGlobalTauri: false)
// ═══════════════════════════════════════════════════════════════════════════════
// When withGlobalTauri is false, Tauri v2 still injects __TAURI_INTERNALS__
// into the webview. Unlike __TAURI__, the internal object has a FLAT structure:
//   invoke / transformCallback / metadata are directly on the root — NOT under .core
const _t = typeof window !== 'undefined' ? window.__TAURI_INTERNALS__ : undefined;

/** Raw IPC invoke: sends a command to the Rust backend
 * @param {string} cmd
 * @param {any} [args]
 * @returns {Promise<any>}
 */
function invoke(cmd, args) {
  if (!_t?.invoke) throw new Error('[API] Tauri IPC not available');
  return _t.invoke(cmd, args);
}

/** Listen to a Tauri event emitted from Rust backend.
 *  Since the event plugin's JS shim isn't loaded without global Tauri,
 *  we manually wire up via transformCallback + raw IPC.
 *
 *  When Tauri v2 fires an event via `WebviewWindow::emit()`, the runtime's
 *  `event_initialization_script` dispatches to the callback registered
 *  here. The callback receives the full TauriEvent object:
 *  `{ event: string, payload: T, id: number }`.
 *
 * @param {string} event
 * @param {(event: { payload: any, event: string, id: number }) => void} handler
 * @returns {Promise<() => void>}
 */
async function listen(event, handler) {
  if (!_t?.transformCallback) throw new Error('[API] Tauri IPC not available');

  const callbackId = _t.transformCallback(handler);
  let eventId;
  try {
    eventId = await invoke('plugin:event|listen', {
      event,
      target: { kind: 'Window', label: 'main' },
      handler: callbackId,
    });
  } catch (e) {
    _t.transformCallback(undefined, false, callbackId);
    throw e;
  }
  return async () => {
    _t.transformCallback(undefined, false, callbackId);
    // Clean up the listener entry from the internal listeners object.
    // Tauri's unlisten_js_script only calls unregisterCallback but does NOT
    // delete `obj[event][eventId]`, leaving a stale entry. This causes
    // emit_to_main to falsely believe a listener still exists and dispatch
    // events to a dead callback (which silently fails, losing the event).
    const obj = /** @type {any} */ (window)['__internal_unstable_listeners_object_id__'];
    if (obj?.[event]) {
      delete obj[event][eventId];
      // If no listeners remain for this event, clean up the event key too
      // so emit_to_main correctly detects "no listeners" and buffers the event.
      if (Object.getOwnPropertyNames(obj[event]).length === 0) {
        delete obj[event];
      }
    }
    await invoke('plugin:event|unlisten', { event, eventId });
  };
}

/** Open URL in system default browser
 * @param {string} url
 * @returns {Promise<void>}
 */
async function openUrl(url) {
  return invoke('plugin:opener|open_url', { url });
}

/** Get a lightweight current-window handle (manual IPC wrapper) */
function getCurrentWindow() {
  const label = _t?.metadata?.currentWindow?.label ?? 'main';
  return {
    label,
    hide:        () => invoke('plugin:window|set_visible', { label, value: false }),
    show:        () => invoke('plugin:window|set_visible', { label, value: true }),
    close:       () => invoke('plugin:window|close',           { label }),
    minimize:    () => invoke('plugin:window|minimize',         { label }),
    maximize:    () => invoke('plugin:window|maximize',         { label }),
    toggleMaximize: () => invoke('plugin:window|toggle_maximize', { label }),
    /** @returns {Promise<boolean>} */
    isMaximized:    () => invoke('plugin:window|is_maximized',   { label }),
    setAlwaysOnTop: (/** @type {boolean} */ v) => invoke('plugin:window|set_always_on_top', { label, value: v }),
    setTitle: (/** @type {string} */ t) => invoke('plugin:window|set_title',         { label, value: t }),
    /** @returns {Promise<boolean>} */
    isVisible:    () => invoke('plugin:window|is_visible',      { label }),
    setFocus:     () => invoke('plugin:window|set_focus',        { label }),
  };
}

// Re-export for all other modules
export { invoke, listen, openUrl, getCurrentWindow };

// ═══════════════════════════════════════════════════════════════════════════════
//  Helpers
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * 设置 API 基地址
 * @param {string} url - 完整的 HTTP 基地址，如 `http://127.0.0.1:9090`
 */
export function setBaseUrl(url) {
  BASE_URL = url;
}

/**
 * 设置 API Secret（用于 Bearer Token 认证）
 * @param {string} s
 */
export function setSecret(s) {
  _state.secret = s || '';
}

/**
 * 判断错误是否为"连接被拒绝"（内核未运行）
 * 用于 apiFetch 和 websocket.js 共享同一检测逻辑。
 *
 * @param {Error} error
 * @returns {boolean}
 */
export function isConnectionRefusedError(error) {
  const msg = typeof error?.message === 'string' ? error.message : '';
  if (!msg) return false;
  return (
    msg.includes('Failed to fetch') ||
    msg.includes('NetworkError') ||
    msg.includes('Connection refused') ||
    msg.includes('ERR_CONNECTION_REFUSED') ||
    msg.includes('Load failed')
  );
}

/**
 * 查询内核是否可达
 * @returns {boolean}
 */
export function isCoreReachable() {
  return _coreReachable;
}

/**
 * 设置内核可达状态（内核重启成功后调用重置为 true）
 * @param {boolean} reachable
 */
export function setCoreReachable(reachable) {
  _coreReachable = reachable;
  if (reachable) {
    _connectionRefusedLogged = false;
  }
}

/**
 * 构造通用请求头
 * @returns {Record<string, string>}
 */
function getHeaders() {
  /** @type {Record<string, string>} */
  const headers = { 'Content-Type': 'application/json' };
  if (_state.secret) {
    headers['Authorization'] = `Bearer ${_state.secret}`;
  }
  return headers;
}

/**
 * 判断是否为"自启动注册表项不存在"的系统错误。
 * Windows 上表现为 os error 2 或中文/英文找不到文件的提示。
 *
 * @param {*} err
 * @returns {boolean}
 */
function isMissingAutostartEntryError(err) {
  const message = String(err || '').toLowerCase();
  return (
    message.includes('os error 2') ||
    message.includes('系统找不到指定的文件') ||
    message.includes('cannot find the file specified')
  );
}

// ═══════════════════════════════════════════════════════════════════════════════
//  REST API — Proxies
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * Remove **every** backend-injected internal name from a `/proxies` response: drop their map
 * entries, scrub their names from every group's `all`, and blank a `now` left pointing at one.
 *
 * Two namespaces live here, and they arrive for different reasons:
 *   · `__jiojiopaw_test__::` — transient diagnostic proxies from the node latency session
 *     (方案B), so imported nodes are reachable via `/proxies/{name}/delay`;
 *   · `__jjp_chain__` / `__jjp_chain_group__::` — a live chain's hop clones and its private
 *     select group.
 *
 * ⭐⭐ CHAIN-2:**这个收口本来就在,只是它只认识第一个命名空间。**
 * 实测:链启用时 hop 克隆与链私有组都在 `GLOBAL.all` 里、链私有组 `hidden` 为假 ⇒
 * 它们以可点击的组和节点出现在代理页上;点下去被 Rust 的选择器闸拒掉,
 * 于是用户看到的是「点了没反应」。
 *
 * ⛔ **`now` 必须一起处理。** 只剔除表项和 `all`,目标组的 `now` 就会留下一个悬空的内部名,
 * 组头会把它原样显示出来 —— 泄漏没有消失,只是换了个地方。置空是诚实的:
 * 那个组里确实没有任何**用户可选**的节点被选中(「此组由链式代理驱动」是后续项)。
 *
 * ⚠ 测速不受影响:`testProxyDetailed()` 按名字直接打 `/proxies/{name}/delay`,不走这张表。
 * @param {any} data - parsed `/proxies` response
 * @returns {any} the same object, with internal proxies removed
 */
function stripInternalProxies(data) {
  const proxies = data?.proxies;
  if (!proxies || typeof proxies !== 'object') return data;
  let found = false;
  for (const name of Object.keys(proxies)) {
    if (isInternalName(name)) {
      delete proxies[name];
      found = true;
    }
  }
  if (found) {
    for (const entry of Object.values(proxies)) {
      const group = /** @type {any} */ (entry);
      if (Array.isArray(group?.all)) {
        // ⭐⭐ **剥之前先记下来「这个组是被链驱动的」。**
        //
        // 链自己产出的可见组只有一个成员,而那个成员是内部名 ⇒ 剥完之后它的 `all` 与 `now`
        // **双双为空**:代理页上会出现一个既没有节点、也没有选中项的组,
        // 而它恰恰是 `MATCH` 指着的、正在承载全部流量的那一个。
        //
        // ⛔ 这个信息只有**这里**知道 —— 剥完就再也推不出来了(空组也可能是订阅里一个
        // 真的空组)。所以在剥的同一处打标,而不是让界面去猜。
        const hadInternal = group.all.some((/** @type {unknown} */ n) => isInternalName(n));
        group.all = group.all.filter((/** @type {unknown} */ n) => !isInternalName(n));
        if (hadInternal) group.chainDriven = true;
      }
      if (isInternalName(group?.now)) group.now = '';
    }
  }
  return data;
}

/**
 * 远程节点源(proxy-providers)里现在一共有多少节点。
 *
 * 只对**正在使用**的订阅有意义 —— 内核只加载当前配置的节点源。`Compatible` 是内核把配置里
 * 直接写的节点包成的伪节点源,那部分卡片已经从文件里数过了,不再算一次。
 * @returns {Promise<number|null>} 读不到时为 null(不是 0 —— 0 会被当成「远程没有节点」)
 */
export async function getRemoteProviderNodeCount() {
  try {
    const res = await apiFetch('/providers/proxies');
    const data = await res.json();
    /** @type {any[]} */
    const providers = Object.values(data?.providers || {});
    return providers
      .filter((p) => p?.vehicleType !== 'Compatible')
      .reduce((n, p) => n + (Array.isArray(p?.proxies) ? p.proxies.length : 0), 0);
  } catch {
    return null;
  }
}

/**
 * 获取全部代理组数据
 * @returns {Promise<Object>} mihomo `/proxies` 响应体（已剔除内部诊断代理）
 * @throws {ApiError} 请求失败时抛出
 */
export async function getProxies() {
  const res = await apiFetch('/proxies');
  return stripInternalProxies(await res.json());
}

/**
 * 切换代理组中的选中节点。
 *
 * **Every** selector write goes through Rust's chain-aware gate
 * (`apply_proxy_selection_if_unowned`) instead of a raw `PUT /proxies/{group}`. A direct write
 * bypassed `CONFIG_TXN_LOCK` and the durable chain state, so clicking any node in a chain's
 * target group silently un-routed the chain while the chain page still showed "applied" — the
 * exact false-success class the chain contract exists to prevent. Routing through Rust also
 * unifies sidecar and service mode (the command picks the data plane itself).
 *
 * This is the single write choke point, mirroring how `stripInternalProxies` is the single
 * read choke point below — new callers get the guarantee for free.
 *
 * @param {string} group - 代理组名称
 * @param {string} name  - 目标节点名称
 * @param {string|null} [expectedProfile] - the profile this write was decided for. Supply it
 *   whenever the call may execute later than it was issued (i.e. from the coordinator queue).
 * @returns {Promise<'applied'|'chain_owned'|'not_applicable'|'profile_changed'|'failed'>}
 *   `applied` = written and verified; `chain_owned` = a durable chain drives this group;
 *   `not_applicable` = Direct mode or an internal runtime name;
 *   `profile_changed` = the active profile is no longer `expectedProfile`, nothing was written;
 *   `failed` = no active profile to write against.
 * @throws {Error} when the backend rejects the write (stale runtime, unknown group, …)
 */
/**
 * The applied-runtime generation, or null when nothing is fully applied.
 *
 * This is the identity a **batch** of selector writes plans against. Reading it
 * once and pinning it on every write in the batch is what makes "the config changed halfway
 * through" a refusal instead of a set of individually-valid writes of stale values.
 * @returns {Promise<number|null>}
 */
export async function getAppliedRuntimeGeneration() {
  const snapshot = /** @type {any} */ (await invoke(COMMANDS.GET_RUNTIME_SNAPSHOT).catch(() => null));
  const generation = snapshot?.appliedGeneration;
  return typeof generation === 'number' ? generation : null;
}

/**
 * @typedef {'applied'|'chain_owned'|'not_applicable'|'runtime_changed'|'profile_changed'|'failed'} SelectionWriteOutcome
 */
/**
 * The selector write receipt (甲-2 · §4.2).
 *
 * Mirrors Rust's `SelectionReceipt`. Every field is a fact established **inside** the config
 * transaction lock — which is the point: `previousMember` read from the caller's `/proxies` cache
 * would be a pre-queue snapshot, and using it to decide which connections to close is how a
 * targeted cleanup quietly becomes a wrong cleanup.
 *
 * ⛔ It carries no connection IDs. Connection enumeration is the cleanup layer's job, outside the
 * lock — see §4.3.
 *
 * @typedef {object} SelectionReceipt
 * @property {SelectionWriteOutcome} outcome
 * @property {string} targetGroup    - the selector Rust actually wrote (normalised)
 * @property {boolean} changed       - false when the group already held this node
 * @property {string|null} [profile]
 * @property {number|null} [generation]
 * @property {string|null} [previousMember]
 * @property {string|null} [selectedMember]
 */

/**
 * @param {string} group
 * @param {string} name
 * @param {string|null} [expectedProfile]
 * @param {number|null} [expectedGeneration] - pin the applied-runtime generation this write was
 *   planned against; Rust refuses (`runtime_changed`) if the running one has moved on.
 * @returns {Promise<SelectionReceipt>}
 */
export async function switchProxy(group, name, expectedProfile = null, expectedGeneration = null) {
  const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
  const active = String(settings?.last_config || '');
  if (!active) return { outcome: 'failed', targetGroup: group, changed: false };
  // A queued request captured the profile it was made for. Re-reading
  // `last_config` here — which is what this function used to do unconditionally — meant a
  // request enqueued under profile A could execute against profile B after a switch, and
  // (because the coordinator persists under the CAPTURED profile) leave B's runtime changed
  // while A's records claim the change. Two layers now stop that: this cheap pre-check, and
  // Rust's `validate_mutation_context`, which compares the passed profile against BOTH the
  // core's and settings' active profile and refuses on any mismatch. The pre-check exists to
  // report the situation as "superseded" rather than as an opaque backend error; Rust remains
  // the atomic authority for the window between these two lines.
  if (expectedProfile && active !== expectedProfile) {
    return { outcome: 'profile_changed', targetGroup: group, changed: false };
  }
  const raw = /** @type {any} */ (await invoke(COMMANDS.PROXY_CHAIN.APPLY_PROXY_SELECTION_IF_UNOWNED, {
    profile: expectedProfile || active,
    targetGroup: group,
    nodeName: name,
    // The command re-reads and cross-checks Settings vs run_config mode itself, which is a
    // stronger guarantee than any value the WebView could pin here.
    expectedMode: null,
    // …but the runtime GENERATION is not something Rust can re-derive: only the caller knows
    // which runtime its plan was computed against.
    expectedGeneration,
  }));
  const outcome = String(raw?.outcome ?? 'failed');
  const known = outcome === 'applied' || outcome === 'chain_owned'
      || outcome === 'not_applicable' || outcome === 'runtime_changed';
  // Only a verified write changes the egress. Announcing it HERE rather than at each call site
  // is the point of this being the single write choke point: every present and future caller
  // notifies subscribers (e.g. the IP-info cache) for free.
  if (outcome === 'applied') Bus.emit(Events.PROXY_SWITCHED, { group, name });
  return {
    outcome: /** @type {SelectionWriteOutcome} */ (known ? outcome : 'failed'),
    // ⛔ `targetGroup` comes from the RECEIPT, not from the `group` argument.
    // They are normally the same string, but the receipt's is the one Rust actually wrote
    // (trimmed, validated, resolved) — and it is what the connection filter matches against
    // `conn.chains`. Filtering by the caller's un-normalised argument would silently miss.
    targetGroup: String(raw?.targetGroup ?? group),
    profile: raw?.profile ?? null,
    generation: typeof raw?.generation === 'number' ? raw.generation : null,
    previousMember: raw?.previousMember ?? null,
    selectedMember: raw?.selectedMember ?? null,
    // A refused write never "changed" anything. Defaulting to false (rather than to the
    // caller's optimism) is what keeps a refusal from triggering a pointless cleanup.
    changed: raw?.changed === true,
  };
}

// ═══════════════════════════════════════════════════════════════════════════════
//  REST API — Config
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * 获取当前核心运行配置
 * @returns {Promise<Object>} mihomo `/configs` 响应体
 * @throws {ApiError} 请求失败时抛出
 */
export async function getConfig() {
  const res = await apiFetch('/configs');
  return res.json();
}

// patchConfig —— 即 runtime `PATCH /configs` —— 已随通用 runtime editor 一并删除
// (发布收口-07 §14.5 · P1-5 L1)：生产代码不得再持有把任意配置片段写回 core 的通道。

// ═══════════════════════════════════════════════════════════════════════════════
//  REST API — Connections
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * 断开所有活跃连接。
 *
 * @param {import('./utils/disconnect-ledger.js').CleanupScope} [scope='full_once'] -
 *   的清理范围，只用于记账，不影响请求本身。默认 `full_once`（配置类操作的
 *   全局边界）；用户手动「全部关闭」应显式传 `manual_full`，否则台账会把用户自己的动作
 *   算成一次程序断流，「一次操作最多断一次」的断言随即变成噪声。
 * @returns {Promise<void>}
 */
export async function closeAllConnections(scope = 'full_once') {
  await apiFetch('/connections', { method: 'DELETE' });
  recordCleanup(scope);
}

/**
 * 获取当前活跃连接列表
 * @returns {Promise<{ connections: Array<object> }>} mihomo `/connections` 响应体
 * @throws {ApiError}
 */
export async function getConnections() {
  const res = await apiFetch('/connections');
  return res.json();
}

/**
 * 关闭**一条**连接（甲-1）。
 *
 * ⛔ **它取代的那个实现是一个正在发生的线上缺陷，不只是甲-2 的前置。** 旧的
 * `closeConnection(id)` 发的是根路径 `DELETE /connections` 外加 `{"ids":[…]}` 请求体：
 *
 * - **service 模式**碰巧是对的 —— 服务侧会把 body 展开成 N 个 `CloseConnection` op；
 * - **sidecar 模式**却把请求原样交给 mihomo，而 mihomo 的路由表里
 *   `DELETE /connections` 就是**关闭全部**，`DELETE /connections/{id}` 才是关一条。
 *   body 被无视。
 *
 * 于是在 sidecar 下，用户在连接详情里点「关闭此连接」、或在卡片上点 ⊘，实际把**所有**连接
 * 都杀了 —— 而 UI 还在报「Connection closed」并只归档那一条。用户看到的就是「莫名其妙全断」。
 *
 * 现在按模式分流，两边都只关一条：
 * - sidecar → `DELETE /connections/{id}`
 * - service → `CloseConnection { id }`（经 {@link pathToDataPlaneOp} 映射）
 *
 * @param {string} id - 连接 ID
 * @param {import('./utils/disconnect-ledger.js').CleanupScope} [scope='selector_targeted']
 * @returns {Promise<void>}
 */
export async function closeConnectionById(id, scope = 'selector_targeted') {
  const raw = String(id ?? '');
  if (!raw) throw new ApiError('closeConnectionById requires a connection id', { endpoint: '/connections' });
  await apiFetch(`/connections/${encodeURIComponent(raw)}`, { method: 'DELETE' });
  recordCleanup(scope, 1);
}

/**
 * 获取一次累计流量快照 `{up, down}`（字节），经 B3 服务 IPC。**仅服务模式**——sidecar 流量走
 * `/traffic` WebSocket 流。调用方对相邻快照做差分得到每秒速率（见 websocket.js）。
 * @returns {Promise<{up:number,down:number}>}
 */
export async function getTrafficSnapshot() {
  const json = await invoke(COMMANDS.SERVICE.DATA_PLANE, { op: { kind: 'GetTrafficSnapshot' } });
  /** @type {any} */
  let d = {};
  try {
    d = json ? JSON.parse(json) : {};
  } catch {
    d = {};
  }
  return { up: Number(d.up) || 0, down: Number(d.down) || 0 };
}

// ═══════════════════════════════════════════════════════════════════════════════
//  REST API — Latency Test
// ═══════════════════════════════════════════════════════════════════════════════

/** 全局延迟测试中止控制器 */
let latencyTestController = new AbortController();

/**
 * 获取当前延迟测试的 AbortSignal（供 worker 循环检查是否被中止）。
 */
export function getLatencyTestSignal() {
  return latencyTestController.signal;
}

/**
 * 重置延迟测试控制器（在每次测速开始前调用）。
 * 必须在 api.js 内部调用，确保每次测速都有新的未中止的 controller。
 *
 * **换新之前先 abort 旧的**。旧实现只 `new` 不 `abort`，于是
 * 「`abortLatencyTests()` → worker 还没到检查点 → 有人 reset」这个顺序会把那次中止
 * **静默撤销**（worker 下次读到的是未中止的新 controller，于是继续跑）；而捕获过旧 signal
 * 的会话则相反 —— 它的 signal 永远不会被后续的 abort 触及，变成停不下来的孤儿。
 *
 * 这与下面 `abortLatencyTests` 的注释**不矛盾**：那条说的是「abort 之后不要立刻 new」，
 * 针对同一次中止内部；这里是「new 之前必须 abort」，针对的是被顶掉的**上一个**会话 ——
 * 它本来就该停。两条一起才构成完整语义：**控制器易主时，旧主必须先被中止。**
 */
export function resetLatencyTestController() {
  latencyTestController.abort();
  latencyTestController = new AbortController();
}

/**
 * 中止所有正在进行的延迟测试。
 *
 * 不再创建新 controller —— 新 controller 在下次测速开始时通过 resetLatencyTestController() 创建。
 * 旧实现中 abort 后立即 new 会导致后续 testProxyDetailed() 绑定到新的未中止 signal，
 * 使 abort 形同虚设。
 */
export function abortLatencyTests() {
  latencyTestController.abort();
}

/**
 * @typedef {'not_found'|'bad_request'|'timeout'|'probe_failed'|'cancelled'|'network'} DelayFailure
 */

/**
 * ⭐ 一次延迟测试**为什么**失败。
 *
 * 测速以前把 HTTP 404 / 400 / 503 / 504、网络异常、超时、中止**全压成 -1**,于是导入节点页上
 * 「探测核里没这个名字(404)」「真的超时」「用户自己取消」看起来一模一样 —— 都是「超时」
 * (「假超时」的形状)。
 *
 * ⛔ 「取消」只能由**调用方的信号**判定,不能看错误本身:服务模式的 delay 通道把**任何**中止
 * (包括我们自己的超时计时器)都报成 `code: 'cancelled'`。
 *
 * @param {unknown} err
 * @param {{ callerCancelled: boolean, localTimedOut: boolean }} how
 * @returns {DelayFailure}
 */
export function classifyDelayFailure(err, { callerCancelled, localTimedOut }) {
  if (callerCancelled) return 'cancelled';
  if (localTimedOut) return 'timeout';
  if (err instanceof ApiError) {
    if (err.status === 404) return 'not_found';
    if (err.status === 400) return 'bad_request';
    if (err.status === 408 || err.status === 504) return 'timeout';
    if (err.status != null) return 'probe_failed';
    if (err.code === 'delay-deadline') return 'timeout';
    if (err.code === 'delay-probe_failed') return 'probe_failed';
    // ⭐ 其余服务码(`core_unavailable` / `ipc_error` / `backpressure` / `unknown`)是
    // **本机测速通道**没走通,不是节点没连通 ⇒ 与连不上内核同类,列表上显示「测速出错」。
    if (typeof err.code === 'string' && err.code.startsWith('delay-')) return 'network';
    if (/** @type {any} */ (err.cause)?.name === 'AbortError') return 'timeout';
  }
  return 'network';
}

/**
 * 测试指定代理节点的延迟,并给出失败分类。成功时 `failure === null`,失败或中止时 `delay === -1`。
 *
 * 使用 Cloudflare `cp.cloudflare.com/generate_204` 作为测试 URL（对齐 CVR +
 * 机场自荐 `cfw-latency-url`；Cloudflare Anycast 经节点出口的可达性远好于 Google gstatic，
 * 减少「节点其实能用却到不了 Google」的假超时），通过 mihomo 的 `/proxies/:name/delay`
 * 端点发起延迟测量。支持全局中止（`abortLatencyTests`）和单次超时。
 *
 * ⛔ **地址不接受调用方覆写。** 曾经有一个 `options.url`(订阅的
 * `cfw-latency-url`)—— 已删除,`FIXED_PROBE_URL` 是前端唯一来源。
 *
 * 只返回 `delay` 的薄包装 `testProxy` 已删 —— 所有调用方早就改用本函数,
 * 它只剩测试在调。
 *
 * @param {string} name - 代理节点名称
 * @param {number} [customTimeout=10000] - 单次测试超时（ms，对齐 CVR 默认 10s）
 * @param {{ signal?: AbortSignal, origin?: {baseUrl: string, secret: string} }} [options] -
 *   Optional per-call abort signal. `origin` points the request at the **probe core**
 *   instead of the running core — same delay semantics, zero effect on the runtime.
 * @returns {Promise<{ delay: number, failure: DelayFailure | null }>}
 */
export async function testProxyDetailed(name, customTimeout = 10000, options = {}) {
  const localController = new AbortController();
  let localTimedOut = false;
  const timeout = setTimeout(() => {
    localTimedOut = true;
    localController.abort();
  }, customTimeout + 1000);

  // 单点重测解耦: bulk/auto-test share the page-level `latencyTestController`.
  // A single-card ping passes its OWN per-node signal (`options.signal`) and must NOT
  // inherit the shared controller's aborted state — otherwise a stale abort (a prior
  // node switch) DOAs the ping, or an in-flight bulk hijacks it. So bind to the global
  // controller ONLY when no per-call signal is given (bulk/auto-test path).
  // 绑定的那个信号就是「调用方取消」的唯一依据(见 classifyDelayFailure)。
  const callerSignal = options.signal ?? latencyTestController.signal;
  const onCallerAbort = () => localController.abort();
  if (callerSignal.aborted) localController.abort();
  else callerSignal.addEventListener('abort', onCallerAbort, { once: true });

  /** @param {unknown} err @returns {{ delay: number, failure: DelayFailure }} */
  const failed = (err) => ({
    delay: -1,
    failure: classifyDelayFailure(err, { callerCancelled: callerSignal.aborted, localTimedOut }),
  });

  try {
    // 地址是产品内置常量,不再接受调用方覆写。
    const apiUrl = `/proxies/${encodeURIComponent(name)}/delay?timeout=${customTimeout}&url=${encodeURIComponent(FIXED_PROBE_URL)}`;

    const res = await apiFetch(apiUrl, {
      signal: localController.signal,
      timeout: customTimeout + 2000,
      ...(options.origin ? { origin: options.origin } : {}),   // 打探测核
    });

    if (res.ok) {
      const data = await res.json();
      // Proto3 service mode returns structured outcomes and reaches this branch only on success;
      // sidecar still defensively treats a missing/non-numeric delay as failed.
      return typeof data.delay === 'number' ? { delay: data.delay, failure: null } : failed(new ApiError('delay response carried no number', { code: 'delay-invalid' }));
    }

    return failed(new ApiError(`HTTP ${res.status}`, { status: res.status }));
  } catch (err) {
    // HTTP 错误(404/503/504)、超时、中止、网络异常 —— 延迟测试中的正常情况,不抛,只分类。
    return failed(err);
  } finally {
    clearTimeout(timeout);
    callerSignal.removeEventListener('abort', onCallerAbort);
  }
}

/**
 * sidecar 双源测速: 用**一次**核侧组测调用测出整组成员延迟。mihomo 在内核内并发
 * 测该组全部成员并返回 `{ 节点名: 延迟ms }` 映射,用作前端逐点池之外的**第二源**(覆盖池尚未
 * 轮到的尾部节点 → 削减总耗时,对齐 CVR 的 `delayGroup`)。测速 URL 用 Cloudflare(对齐单点)。
 *
 * **主核路径仅 sidecar 模式**:服务模式数据面无组测 op(服务把单点 delay 的 URL/超时钉死做反
 * SSRF·组测未接 proto),故打主核的调用方须 `getApiMode() === 'sidecar'` 时才用本函数;
 * 组测端点不可用时返回 `{}` → 优雅降级为「仅前端池」。
 *
 * ⭐ **传 `origin` 时打的是探测核,不受上面那条模式限制** ——
 * 探测核是 GUI 自己起的普通 HTTP 端点,不经过模式分流,所以服务模式下同样可用。
 * 导入节点页因此第一次有了与代理页对等的第二源。
 *
 * @param {string}  groupName            - mihomo 代理组标识符
 * @param {number}  [timeout=10000]      - 每成员超时(ms·对齐单点默认)
 * @param {{ signal?: AbortSignal, origin?: {baseUrl: string, secret: string} }} [options] -
 *   可选中止信号(批量会话控制器);`origin` 把这一发指向**探测核**。
 *   ⛔ 曾经有一个 `options.url` 覆写(订阅的 `cfw-latency-url`)—— 已删除,
 *   地址固定为 `FIXED_PROBE_URL`。
 * @returns {Promise<Record<string, number>>} 成员→延迟 映射(失败/中止/端点缺失时为 `{}`)
 */
export async function testGroupDelay(groupName, timeout = 10000, options = {}) {
  try {
    const apiUrl = `/group/${encodeURIComponent(groupName)}/delay?timeout=${timeout}&url=${encodeURIComponent(FIXED_PROBE_URL)}`;
    const res = await apiFetch(apiUrl, {
      signal: options.signal,
      timeout: timeout + 2000,
      ...(options.origin ? { origin: options.origin } : {}),   // 打探测核
    });
    if (!res.ok) return {};
    const data = await res.json();
    if (!data || typeof data !== 'object') return {};
    /** @type {Record<string, number>} */
    const out = {};
    // mihomo 返回 `{name: delayInt}`;个别版本可能包成 `{name: {delay:int}}` — 两种都收,
    // 非数值(失败成员通常被省略)不填,留给前端池处理。
    for (const [name, val] of Object.entries(data)) {
      const d = typeof val === 'number'
        ? val
        : (val && typeof val === 'object' && typeof (/** @type {any} */ (val).delay) === 'number'
          ? /** @type {any} */ (val).delay
          : null);
      if (d != null) out[name] = d;
    }
    return out;
  } catch {
    // 端点缺失(404)/网络异常/中止:best-effort,静默降级为仅前端池。
    return {};
  }
}

// ═══════════════════════════════════════════════════════════════════════════════
//  Tauri Commands — AutoStart / Config / Core
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * 启用系统开机自启动
 * @returns {Promise<boolean>} 是否成功
 * @throws {Error}
 */
export async function enableAutoStart() {
  // 经后端启用 —— 它在插件写完之后给启动路径补上引号(插件写的不带引号)。
  await invoke(COMMANDS.AUTOSTART_ENABLE);
  return true;
}

/**
 * 禁用系统开机自启动。
 * 若当前未启用或注册表项不存在，直接返回 false 而不抛异常。
 *
 * @returns {Promise<boolean>} 是否成功禁用
 * @throws {Error}
 */
export async function disableAutoStart() {
  try {
    const enabled = await isAutoStartEnabled();
    if (!enabled) return false;
    await invoke('plugin:autostart|disable');
    return true;
  } catch (err) {
    if (isMissingAutostartEntryError(err)) return false;
    throw err;
  }
}

/**
 * 查询系统开机自启动是否已启用
 * @returns {Promise<boolean>}
 */
export async function isAutoStartEnabled() {
  try {
    return await invoke('plugin:autostart|is_enabled');
  } catch (err) {
    apiLogger.debug('isAutoStartEnabled failed:', err);
    return false;
  }
}

/**
 * 在系统文件管理器中打开配置文件夹
 * @returns {Promise<void>}
 * @throws {Error}
 */
export async function openConfigFolder() {
  return invoke(COMMANDS.OPEN_FOLDER);
}

/**
 * 重启 mihomo 核心，并同步更新本模块及 websocket 模块的连接参数。
 *
 * @param {string}   configPath        - 配置文件路径
 * @param {string[]} [customArgs=[]]   - 传递给核心的额外命令行参数
 * @returns {Promise<{ port: number, secret: string, active_config: string | null }>} 核心启动结果（含 port、secret、active_config 等）
 * @throws {Error}
 */
export async function restartCore(configPath, customArgs = []) {
  // eslint-disable-next-line no-console
  console.log(`[API] restartCore called (config=${configPath})`);
  // pid 在**重启之前**读，否则拿到的是新核的。读失败不阻断重启 —— 观测探针
  // 永远不能成为它所观测的那条路径的新失败源。
  const pidBefore = await getCorePid().catch(() => null);
  const coreResult = await invoke(COMMANDS.START_CORE, {
    configPath,
    test: false,
    customArgs,
    force: true,
  });
  // Service mode (Path B): the Windows service owns the core (spawned as SYSTEM with
  // an external-controller-pipe), so there is no direct HTTP endpoint or secret for the
  // GUI. Data-plane calls go over the pipe (apiFetch service branch). The mode is an
  // EXPLICIT field — not an empty-secret sentinel — so lifecycle never mistakes it for a
  // failed start. See Docs/客户端/62 §十六.
  if (coreResult.api_mode === 'service') {
    setApiMode('service');
    setCoreReachable(true);
    // 服务模式的 pid 两次都是 null(见 CoreHandle::core_pid 的理由)。仍然记这一笔:重启**次数**
    // 才是「一次操作最多断一次」的判据,pid 只是佐证。少记一次会让台账在服务模式下失明。
    recordRestart(pidBefore, null);
    Bus.emit(Events.CORE_RESTARTED);
    return coreResult;
  }
  // Sidecar mode (today): talk to the GUI-spawned core over HTTP.
  setApiMode('sidecar');
  setBaseUrl(`http://127.0.0.1:${coreResult.port}`);
  setSecret(coreResult.secret);
  setWsBaseUrl(`ws://127.0.0.1:${coreResult.port}`);
  setWsSecret(coreResult.secret);
  setCoreReachable(true);
  recordRestart(pidBefore, await getCorePid().catch(() => null));
  Bus.emit(Events.CORE_RESTARTED);
  return coreResult;
}

/**
 * 观测：当前内核的 OS pid。
 *
 * 无核、或服务持核时返回 `null`（服务模式的 pid 只在服务侧，取它要一次 Status 管道往返，
 * 而这必须是同步零 IPC 的读 —— 理由见 Rust 侧 `CoreHandle::core_pid`）。
 *
 * 用途：在一次操作前后各读一次。pid 变了就是**真的重启过**，无论台账有没有记上；pid 没变
 * 则证明那次应用**确实是热的**。它与台账的重启计数**互为独立证据** —— 只信其中一个，就会
 * 重蹈那条覆辙：只查一张表，必然得出「这条路径不断线」的错误结论。
 *
 * @returns {Promise<number|null>}
 */
export async function getCorePid() {
  const pid = /** @type {any} */ (await invoke(COMMANDS.GET_CORE_PID));
  return typeof pid === 'number' ? pid : null;
}

/**
 * Attempt a subscription switch as an in-place HOT reload (sidecar only, no
 * process restart, port/secret preserved). The backend assembles the target profile and, only
 * when the running core is a reachable sidecar and no process-level field changes, reloads via
 * mihomo `PUT /configs`. Returns `{ outcome: 'applied', proxy_port, active_config }` on success
 * or `{ outcome: 'cold_required' }` when the caller must fall back to a cold `restartCore`,
 * or `{ outcome: 'rejected', reason }` when the TARGET config itself was refused before the core
 * was touched (assembly failed / `mihomo -t` rejected) — the old runtime is intact and a cold
 * restart with the same config would only take a working core down.
 * @param {string} configName - Target config file name
 * @returns {Promise<{ outcome: 'applied'|'cold_required'|'rejected', proxy_port?: number|null, active_config?: string, reason?: string }>}
 */
export async function switchConfigHot(configName) {
  return /** @type {any} */ (await invoke(COMMANDS.SWITCH_CONFIG_HOT, { profile: configName }));
}

/**
 * Switch to a different subscription config with full lifecycle management.
 * Shared by UI subscription switch and tray subscription switch.
 *
 * @param {string} configName - Target config file name
 * @param {string[]} [customArgs=[]] - Custom core arguments
 * @returns {Promise<Object>} coreResult from restartCore
 */
// Note: switchToConfig has been moved to ui/lifecycle.js to avoid layering violations.
// Import it from there instead of from api.js.

/**
 * ⭐ 读内核日志「`floor` 之后**最新的** `limit` 行」(后端从文件末尾往回数,不从开头重放)。
 * `path` = `floor` 指的是哪个文件;与当前日志文件不同 ⇒ 后端从 0 起算并报 `rotated`。回答里的 `path` 是当前文件。
 * @param {number} floor - Byte offset; only lines after it are returned
 * @param {number} limit - Max lines (newest kept)
 * @param {string|null} path - File the floor refers to
 * @returns {Promise<{lines: string[], next_offset: number, file_size: number, has_more: boolean, rotated?: boolean, path?: string}>}
 */
export async function readCoreLogTail(floor, limit, path) {
  return invoke(COMMANDS.READ_LOG, { offset: floor, limit, tail: true, path });
}
