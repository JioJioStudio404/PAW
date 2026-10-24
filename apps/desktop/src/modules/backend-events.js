// @ts-check
// ═══════════════════════════════════════════════════════════════════════════════
//  backend-events.js — Global Backend Event Listener
// ═══════════════════════════════════════════════════════════════════════════════
//  Registers backend-event and prism-event listeners at app startup.
//  Events are accumulated in _extLogEvents for the logs page to render.
//  安静 UI(doc 30):fatal/error 不再弹 toast,改为触发导航「运行日志」红点。
// ═══════════════════════════════════════════════════════════════════════════════

import { listen } from '../api.js';
import { setAppLogSink } from '../utils/logger.js';
import { recordCleanup, recordReload, recordRestart } from '../utils/disconnect-ledger.js';
import { Bus, Events } from '../ui/events.js';
import { mapStatusMessage } from '../i18n.js';

/**
 * 日志时间的格式。⭐ 只关掉 12 小时制(hour12 设为 false)时,Chromium 选的是 h24 —— 午夜显示成 `24:05:03`(本机实测);
 * 必须指明 `hourCycle: 'h23'`。
 * @type {Intl.DateTimeFormatOptions}
 */
const CLOCK = { hourCycle: 'h23', hour: '2-digit', minute: '2-digit', second: '2-digit' };

/** 内核 / Geo 更新上一条记进日志的阶段(只记阶段变化,不记每个百分比)。 */
let lastDownloadStage = '';
/** 上一条阶段的时间。隔了一阵还是同一个阶段 ⇒ 是新的一次更新(或重试),照记。 */
let lastDownloadStageAt = 0;
const DOWNLOAD_STAGE_DEDUPE_MS = 60_000;
/**
 * 每次更新的第一个阶段 —— 见到它就是新的一次更新,永远照记。只靠时间窗的话,
 * 第一步就失败、一分钟内重试,重试的第一行会被吞掉。
 */
const UPDATE_START_STAGES = new Set(['Preparing to update Mihomo core...', 'Fetching verification info...']);

// ── State ─────────────────────────────────────────────────────────────────────

/**
 * `module` / `code` 只有后端事件有:行内不显示,悬停与搜索可见。
 * @type {Array<{ type: string, message: string, timestamp: string, source?: string, module?: string, code?: number }>}
 */
let _extLogEvents = [];

/** @type {Set<string>} */
const _recentErrors = new Set();

/** @type {(() => void) | null} */
let _prismEventUnlisten = null;

/** @type {(() => void) | null} */
let _backendEventUnlisten = null;

/** @type {(() => void) | null} */
let _coreDownloadUnlisten = null;

/** @type {(() => void) | null} 协调器内部的 reload/restart 边界。 */
let _applyBoundaryUnlisten = null;

/** @type {((entry: { type: string, message: string, timestamp: string, source?: string }) => void) | null} */
let _onNewEvent = null;

/** @type {(() => void) | null} 有新 error/warning 到达时通知(导航红点)。 */
let _onError = null;

/** @type {boolean} 订阅者注册前到达的 error/warning 挂起标记 —— 订阅时回放,防"启动早期错误漏点红点"(F2)。 */
let _pendingError = false;

/** 通知红点订阅者;订阅者尚未注册(如内核启动失败早于 initNavigation)则挂起,待订阅时回放。 */
function notifyError() {
    if (_onError) _onError();
    else _pendingError = true;
}

// ── Public API ────────────────────────────────────────────────────────────────

/**
 * Subscribe to new events. Called by logs page when it mounts.
 * @param {(entry: { type: string, message: string, timestamp: string, source?: string }) => void} callback
 */
export function subscribeToEvents(callback) {
    _onNewEvent = callback;
}

/**
 * 订阅"有新 error/warning"事件 —— 导航栏用于点亮「运行日志」红点。
 * 单订阅者(导航是单例),应用启动时注册一次。注册时若已有挂起错误(早于本订阅到达),立即回放一次。
 * @param {() => void} callback
 */
export function subscribeToErrors(callback) {
    _onError = callback;
    if (_pendingError) {
        _pendingError = false;
        callback();
    }
}

/**
 * 推入一条应用消息到共享事件 store(`source:'app'`),供「应用日志」渲染。
 * 由 `showNotification` 转发(安静 UI:不再弹 toast);error/warning 额外触发导航红点。
 * @param {'info'|'success'|'warning'|'error'} type
 * @param {string} message
 * @param {string|null} [title]
 */
export function addAppMessage(type, message, title = null) {
    const text = title ? `${title} — ${message}` : message;
    const entry = {
        type,
        message: text,
        timestamp: new Date().toLocaleTimeString('en-US', CLOCK),
        source: 'app',
    };
    _extLogEvents.push(entry);
    if (_extLogEvents.length > 500) {
        _extLogEvents = _extLogEvents.slice(-500);
    }
    _onNewEvent?.(entry);
    if (type === 'error' || type === 'warning') {
        notifyError();
        // 无障碍:去 toast 后仍向屏幕阅读器播报失败/警告(视觉隐藏的 live region)。
        const live = document.getElementById('app-live-region');
        if (live) live.textContent = text;
    }
}

// 选定模块的 logger error 进应用日志(见 utils/logger.js 的说明)。
setAppLogSink((text) => addAppMessage('error', text));

/**
 * Unsubscribe from new events. Called by logs page when it unmounts.
 */
export function unsubscribeFromEvents() {
    _onNewEvent = null;
}

/**
 * Get accumulated events (for logs page to render).
 * @returns {Array<{ type: string, message: string, timestamp: string, source?: string }>}
 */
export function getExtLogEvents() {
    return _extLogEvents;
}

/**
 * Clear all accumulated events.
 */
export function clearExtLogEvents() {
    _extLogEvents = [];
}

/**
 * Register global backend-event and prism-event listeners.
 * Call once at app startup.
 * @returns {Promise<void>}
 */
export async function initBackendEventListeners() {
    // Already initialized —— ⚠ 这道门必须列**全部**监听器。它原本只数前两个,于是每加一条新监听
    // 就多一个「首次调用没装上就永远装不上」的隐形缺口(同形:漏一处不会变红)。
    // 每条监听内部也各自有 `if (!_xxx)` 幂等门,所以这里少列一个不会重复注册,只会**永不注册**。
    if (_backendEventUnlisten && _prismEventUnlisten && _coreDownloadUnlisten && _applyBoundaryUnlisten) return;

    // Listen for prism events (variable updates, etc.)
    if (!_prismEventUnlisten) {
        try {
            _prismEventUnlisten = await listen('prism-event', (/** @type {{ payload: any }} */ event) => {
                const payload = event.payload;
                if (!payload || payload.__diag) return;

                // PrismEvent payload format:
                //   Flattened: { "type": "ConfigReloaded", "success": true, "message": "..." }
                //   Tagged:    { "ConfigReloaded": { "success": true, "message": "..." } }
                let type = 'Unknown';
                let message = '';
                let data = payload;

                if (payload.type && typeof payload.type === 'string') {
                    // Flattened format
                    type = payload.type;
                    data = payload;
                } else {
                    // Tagged enum format
                    const variants = ['ConfigReloaded', 'PatchFailed', 'PatchApplied', 'WatcherEvent', 'WatcherStatus', 'RulesChanged'];
                    for (const v of variants) {
                        if (payload[v] !== undefined) {
                            type = v;
                            data = payload[v];
                            break;
                        }
                    }
                }

                if (typeof data === 'object' && data !== null) {
                    if (data.message) message = data.message;
                    else if (data.error) message = data.error;
                    else if (data.file) message = `${data.change_type || 'changed'}: ${data.file}`;
                    else if (type === 'WatcherStatus') message = data.running ? `Watching ${data.watching_count} dir(s)` : 'Watch stopped';
                    else if (type === 'PatchApplied') {
                        const pid = data.patch_id || data.id || '';
                        const parts = [];
                        const a = data.added || data.added_count || 0;
                        const r = data.removed || data.removed_count || 0;
                        const m = data.modified || data.modified_count || 0;
                        if (a) parts.push(`+${a}`);
                        if (r) parts.push(`-${r}`);
                        if (m) parts.push(`~${m}`);
                        const stats = parts.length ? ` [${parts.join(' ')}]` : '';
                        const dur = data.duration || data.elapsed ? ` in ${data.duration || data.elapsed}` : '';
                        message = `${pid}${stats}${dur}`;
                    }
                    else if (type === 'RulesChanged') {
                        const parts = [];
                        const a = data.added || data.added_count || 0;
                        const r = data.removed || data.removed_count || 0;
                        const m = data.modified || data.modified_count || 0;
                        if (a) parts.push(`+${a} added`);
                        if (r) parts.push(`-${r} removed`);
                        if (m) parts.push(`~${m} modified`);
                        message = parts.length ? parts.join(', ') : 'no changes';
                    }
                    else message = JSON.stringify(data);
                } else {
                    message = String(data);
                }

                const entry = {
                    type,
                    message,
                    timestamp: new Date().toLocaleTimeString('en-US', CLOCK),
                };
                _extLogEvents.push(entry);
                if (_extLogEvents.length > 500) {
                    _extLogEvents = _extLogEvents.slice(-500);
                }
                _onNewEvent?.(entry);
                // PatchFailed 是真失败 → 点亮导航红点(F3);其余 prism 事件仅入日志。
                if (type === 'PatchFailed') notifyError();
            });
        } catch {
            // Tauri event API not available (e.g. in browser dev mode)
        }
    }

    // Listen for backend structured events
    if (!_backendEventUnlisten) {
        try {
            _backendEventUnlisten = await listen('backend-event', (/** @type {{ payload: any }} */ event) => {
                const { level, module, code, message, timestamp } = event.payload;
                if (!level || !module) return;

                // 参考 Clash Verge Rev:行内只放消息本身;`[模块] #事件码` 对用户没有意义,
                // 移到悬停提示与搜索里(落盘日志照旧带码,见 `backend_event.rs`)。
                const entry = {
                    type: level,
                    message: String(message ?? ''),
                    module: String(module),
                    code: Number(code),
                    timestamp: (timestamp && timestamp > 0)
                        ? new Date(timestamp).toLocaleTimeString('en-US', CLOCK)
                        : new Date().toLocaleTimeString('en-US', CLOCK),
                    source: 'backend',
                };
                _extLogEvents.push(entry);
                if (_extLogEvents.length > 500) {
                    _extLogEvents = _extLogEvents.slice(-500);
                }
                _onNewEvent?.(entry);

                // Fatal/Error → 导航红点(dedup by module:code, 10s window)。
                // 安静 UI:不弹 toast;事件已在上方进入 store,此处仅点亮红点。
                // 注:后端海量 emit_warn!(52 处)刻意不点红点,仅入日志,避免噪声。
                if (level === 'fatal' || level === 'error') {
                    const key = `${module}:${code}`;
                    if (_recentErrors.has(key)) return;
                    _recentErrors.add(key);
                    setTimeout(() => _recentErrors.delete(key), 10_000);
                    notifyError();
                }
            });
        } catch {
            // Tauri event API not available
        }
    }

    if (!_coreDownloadUnlisten) {
        try {
            _coreDownloadUnlisten = await listen('core-download-status', (/** @type {{payload: {status_text?: string, progress?: number}}} */ event) => {
                const status = event.payload || {};
                // 这里曾往 store 写 `coreUpdateProgress` / `coreUpdateStatus` —— 两个键
                // **从未声明**（写入被静默丢弃）**且全仓无人读取**。已删除:进度对用户的呈现由下面
                // 这行 `addAppMessage` 承担,一直有效。留着两行写死的写入只会掩盖「这条路径写错了
                // 也不会有人发现」这个事实。
                // ⭐ 以前每收到一个下载块就记一条(「Downloading core... 52% (52%)」上千条),把 500 条的
                //   应用日志整个冲掉。现在只记**阶段变化**(准备 / 下载 / 校验 / 解压 / 写入 / 重启),百分比不进日志;
                //   阶段文字按界面语言显示。
                const text = String(status.status_text || '');
                if (!text || /\d+%\s*$/.test(text)) return;
                const now = Date.now();
                if (text === lastDownloadStage && !UPDATE_START_STAGES.has(text) && now - lastDownloadStageAt < DOWNLOAD_STAGE_DEDUPE_MS) return;
                lastDownloadStage = text;
                lastDownloadStageAt = now;
                addAppMessage('info', mapStatusMessage(text));
            });
        } catch {
            // Event API unavailable in browser-only mode.
        }
    }

    // 协调器内部的应用边界 —— 台账原本只看得见前端调用的原语,
    // 后端的服务模式冷重启完全隐形(§2.5 病灶五)。这条监听补上另一半。
    //
    // ⭐ **归属由后端带回**(§15.2 B-4):事件里的 `operationId` 就是发起它的那次操作。
    // 从前靠「当前唯一在途操作」猜 —— 而 Tauri 事件可能在 IPC 已 resolve、操作范围已收尾
    // **之后**才到,那时猜出来的是 null;两个操作重叠时更直接标成不可信。
    // 前端自己调的原语(closeAllConnections 等)没有回执可带,仍走环境归属兜底。
    if (!_applyBoundaryUnlisten) {
        try {
            _applyBoundaryUnlisten = await listen('runtime-apply-boundary', (/** @type {{ payload: {effect?: string, plane?: string, detail?: string, operationId?: string} }} */ event) => {
                const { effect, plane, detail, operationId } = event.payload || {};
                const where = plane === 'service' ? 'service' : 'sidecar';
                if (effect === 'cold_restart') {
                    // 服务模式的 pid 两侧都拿不到(见 api.js recordRestart 处的说明),
                    // 重启**次数**才是判据。
                    recordRestart(null, null, { source: 'backend', plane: where, detail, operationId });
                    // ⭐ 配套:协调器冷重启后,进程真的换了 —— 流量 WS 必须重连,
                    // 只挂在 CORE_RESTARTED 上的那批 UI 也必须刷新。
                    //
                    // **由后端来发**,而不是前端按 `getApiMode()==='service'` 猜:前端那种猜法
                    // 在 P3(服务模式改热重载)落地当天就会变成错的,而且是**静默**错 —— 恰好是
                    // 病灶二(下层能力变了、上层成本模型没有失效检测)的同一形状。
                    Bus.emit(Events.CORE_RESTARTED);
                } else if (effect === 'hot_reload') {
                    recordReload(where, detail, 'backend', operationId);
                } else if (effect === 'cleanup') {
                    // ⭐⭐⭐ **后端自己发起的一次全关连接。**
                    //
                    // 它此前在台账里结构性不存在 —— 三个调用点(模式切换清理 / 链的激活恢复 /
                    // reconcile)一条都不入账,于是「删掉一次多余的断流 ≠ 这条路径不再断线」
                    // **无法被证伪**:台账全绿只说明没有人记账。
                    //
                    // `full_once` 而不是 `restart_implied`:进程没换,只是连接被全关。
                    recordCleanup('full_once', -1, { source: 'backend', plane: where, detail, operationId });
                }
            });
        } catch {
            // Event API unavailable in browser-only mode.
        }
    }
}

/**
 * Cleanup function for app shutdown.
 * @returns {void}
 */
export function cleanupBackendEventListeners() {
    _prismEventUnlisten?.();
    _backendEventUnlisten?.();
    _coreDownloadUnlisten?.();
    _applyBoundaryUnlisten?.();
    _prismEventUnlisten = null;
    _backendEventUnlisten = null;
    _coreDownloadUnlisten = null;
    _applyBoundaryUnlisten = null;
}
