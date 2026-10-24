// @ts-check
/**
 * Tray management - system tray icon, menu, and event listeners.
 * Extracted from ui.js for modularity.
 */

import { invoke, listen } from '../api.js';
import { translations, currentLang } from '../i18n.js';
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { trayLogger } from '../utils/logger.js';
import { appStore } from './state.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { isWindows } from './platform.js';

// --- System proxy switch on the console page ---

/** @type {Promise<typeof import('./sysproxy.js')>|null} */
let _sysProxyModule = null;

/**
 * 让控制台的「系统代理」开关跟上实际状态。sysproxy.js 动态加载(避免与它循环依赖),**只加载一次**:
 * 以前每处各自 `import()`,同步一轮里连发几次时并发加载同一个模块,测试里偶发拿到真模块(替身失效)。
 * @returns {Promise<void>}
 */
function refreshSysProxyUI() {
    _sysProxyModule ??= import('./sysproxy.js');
    return _sysProxyModule.then((m) => m.updateSysProxyUI());
}

// --- Tray event listener cleanup ---

/** @type {Array<() => void>} */
let _trayEventUnlisteners = [];

export function cleanupTrayEventListeners() {
    _trayEventUnlisteners.forEach(unlisten => {
        if (typeof unlisten === 'function') {
            unlisten();
        }
    });
    _trayEventUnlisteners = [];
}

// --- Tray status ---

export async function updateTrayStatus() {
    const isTunEnabled = appStore.get('isTunEnabled');
    const isSysProxyEnabled = appStore.get('isSysProxyEnabled');
    let mode;
    if (isTunEnabled) mode = 'tun';
    else if (isSysProxyEnabled) mode = 'sysproxy';
    else mode = 'default';

    try {
        await invoke(COMMANDS.CHANGE_TRAY_ICON, { mode });
    } catch (err) {
        trayLogger.error('Failed to update tray icon', err);
    }
}

// --- Tray menu ---

export async function updateTrayMenu() {
    const langKey = /** @type {'en'|'zh'} */(currentLang);
    const t = /** @type {Record<string, string>} */(translations[langKey]);

    const sysProxyEnabled = appStore.get('isSysProxyEnabled');
    const tunEnabled = appStore.get('isTunEnabled');

    // 模式取自本地 store，**不再打 HTTP `/configs`**。
    //
    // 旧实现在这里 `await getConfig()`，而 `updateTrayMenu()` 挂在三条 store 订阅上
    // （`main.js:120-122`），启动窗口内就会触发 —— 那时 `_state.secret` 还没赋值
    // （只在 `api.js` 的 `start_core` 返回后设一次），于是必然 401，然后 `catch` 里把
    // `currentMode` 回落成 `'rule'`：**用户实际是 global/direct 时，托盘把「规则」显示成选中**。
    // 花了一整轮把 `●/○` 冒充勾选改成原生勾选，就是为了勾选可信；这个回落把它还了回去。
    //
    // CVR 正是这么做的：托盘的模式来自本地 `Config::clash()`（`core/tray/mod.rs:214`），
    // 真需要 API 的那部分（代理节点子菜单）才走 mihomo，且带 1s 超时 + 失败降级为 `None`。
    //
    // `null`（还没学到真实模式）→ 传空串，Rust 侧 `mode == "rule"|"global"|"direct"` 三条比较
    // 全不成立 → **三个都不勾**。宁可不显示勾选，也不显示一个可能错的勾选。
    const currentMode = appStore.get('currentOutboundMode') || '';

    try {
        await invoke(COMMANDS.UPDATE_TRAY_FULL_MENU, {
            params: {
                showText: t.trayShow || "Show PAW",
                quitText: t.trayQuit || "Quit",
                sysProxyText: t.traySysProxy || "System Proxy",
                tunText: t.trayTunMode || "TUN Mode",
                ruleText: t.rule || "Rule",
                globalText: t.global || "Global",
                directText: t.direct || "Direct",
                // ⭐ Windows 托盘悬停速率的两个方向标签。它们不进菜单,只喂 tooltip ——
                // 但来源与菜单文案完全相同(当前界面语言),所以走同一条推送,
                // 免得给「现在是哪种语言」造第二个权威。
                // ⚠ Rust 侧这两个字段**没有 serde default**:漏传会让整条命令报错,
                //   而不是悄悄回落英文。宁可炸,也不要「中文界面永远显示 Download」。
                trafficDownText: t.trayTrafficDown || "Download",
                trafficUpText: t.trayTrafficUp || "Upload",
                sysProxyEnabled,
                tunEnabled,
                currentMode,
            },
        });
    } catch (err) {
        trayLogger.error('Failed to update tray menu', err);
    }
}

// --- Tray event listeners ---

export async function initTrayEventListeners() {
    if (_trayEventUnlisteners.length > 0) return;

    // Listen for sys proxy toggle from tray
    const unlisten1 = await listen('tray-sysproxy-changed', async (event) => {
        /** @type {any} */
        const ev = event;
        const enabled = ev.payload;
        const toggle = /** @type {HTMLInputElement | null} */ (document.getElementById('sys-proxy-toggle'));

        // Rust backend has already toggled the system proxy; just sync the UI.
        appStore.set('isSysProxyEnabled', enabled);
        if (toggle) toggle.checked = enabled;
        void refreshSysProxyUI();
        // appStore.subscribe in main.js already triggers updateTrayMenu()
    });
    _trayEventUnlisteners.push(unlisten1);

    // Listen for TUN toggle from tray
    const unlisten2 = await listen('tray-tun-changed', async (event) => {
        /** @type {any} */
        const ev = event;
        if (appStore.get('isNetworkUpdating')) return;

        const enabled = ev.payload;
        const toggle = /** @type {HTMLInputElement | null} */ (document.getElementById('tun-proxy-toggle'));

        if (toggle) {
            toggle.checked = enabled;
            toggle.dispatchEvent(new Event('change'));
            setTimeout(async () => {
                try { await invoke(COMMANDS.RELEASE_TUN_TOGGLE); } catch (_) {}
            }, 60000);
        } else {
            try { await invoke(COMMANDS.RELEASE_TUN_TOGGLE); } catch (_) {}
        }
    });
    _trayEventUnlisteners.push(unlisten2);

    // Listen for mode change from tray. The backend now persists + rebuilds the mode
    // directly (works in lightweight mode); here we only surface failure and refresh UI.
    const unlisten3 = await listen('tray-mode-changed', async (event) => {
        /** @type {any} */
        const ev = event;
        const { mode, ok, error, receipt } = ev.payload;

        if (ok === false) {
            showNotification(withDetail(/** @type {any} */ (translations)[currentLang]?.modeSwitchFailed || 'Mode switch failed', error), 'error');
            return;
        }
        if (receipt?.outcome === 'superseded') return;
        // ⭐⭐ §35.1 W-1:判据是 `modeSwitched`,**不是 outcome 的名字**。
        // 同一个 `declined` 在冷路径上意味着「模式已经切了、只是没能设定节点」——
        // 按名字分支会让托盘在模式真的变了之后仍然说「没切」(§34.2)。
        if (receipt?.modeSwitched === false) {
            showNotification(withDetail(/** @type {any} */ (translations)[currentLang]?.modeSwitchFailed || 'Mode switch failed', receipt.reason), 'error');
            return;
        }

        // ⭐⭐ **切完之后要做的事只有一份,就在 `afterModeSwitch` 里。**
        //
        // 托盘这条路的切换整个发生在 Rust 里,前端只收到这个事件 —— 它是这条路径上
        // **唯一**一次「运行时变了」的通知,所以这里少做一件,就没有第二次机会补。
        //
        // ⛔ 这一行的来历值得记:§28.6 U5 发现「托盘缺了控制台有的缓存作废」并补上,
        // 而**反方向**(控制台缺了托盘有的 `syncCoreConfig`)在真机上又漏了整整一轮(§31.2)。
        // 8 件切后动作 × 3 个入口 = 24 格,当时全勾的只有 2 行。⇒ 收成一处,方向问题不再存在。
        //
        // ⚠ U5 当年那句「主界面与快捷键都走 `lifecycle.switchProxyMode`,那里有作废」
        // 是**错的**:`switchProxyMode` 的作废只在 `cold_required` 分支里,热路径靠后端
        // 的 `runtime-applied`,而快捷键这条路连那都没接全(§33.5)。
        try {
            const { afterModeSwitch } = await import('./modes.js');
            await afterModeSwitch(mode);
        } catch (_) {}
        // ⛔⛔ **这里原本会补一刀 `closeAllConnections()`,现在一刀都不补。**
        //
        // 补刀的历史:最早无条件全关 → 后来改成「按 `cleanupScope` 判」。
        // 两版都对了一半,错的那一半在**时机**:清理发生在选择器就位**之前**,
        // 而首次切到全局时 GLOBAL 还是 DIRECT ⇒ 这一刀会推着所有应用立刻经直连重连。
        //
        // 现在清理由 `run_mode_transition` 在**选择就位之后**自己做完,
        // `receipt.cleanupPerformed` 是**观测值**。前端再补 = 二次断流。
        //
        // ⚠ 不再有「字段缺失就按旧行为兜底」那一支:它兜的是「要不要关」,
        // 而现在的问题从来不是要不要,是**谁来关、什么时候关** —— 答案唯一,没有兜底的余地。
        const { describeModeSwitchWarning } = await import('./modes.js');
        const lang = localStorage.getItem('lang') || 'en';
        const tr = /** @type {any} */ (translations)[lang] || /** @type {any} */ (translations).en;
        const warning = describeModeSwitchWarning(receipt, tr);
        if (warning) showNotification(warning, 'error');
    });
    _trayEventUnlisteners.push(unlisten3);
}

// --- Unified periodic sync ---

/** @type {ReturnType<typeof setInterval> | null} */
let _unifiedSyncInterval = null;

export function startUnifiedSync() {
    if (_unifiedSyncInterval) {
        clearInterval(_unifiedSyncInterval);
    }
    /** @type {any} */
    const win = window;
    if (win._sysProxyPollInterval) {
        clearInterval(win._sysProxyPollInterval);
        win._sysProxyPollInterval = null;
    }

    // Crash recovery: if ownership marker exists from a previous crash, restore proxy immediately
    (async () => {
        try {
            const status = await invoke(COMMANDS.GET_SYS_PROXY_STATUS);
            if (status?.state === 'owned' && !status?.enabled) {
                noteAutoRestore(Date.now());
                await invoke(COMMANDS.RESTORE_SYS_PROXY);
                appStore.set('isSysProxyEnabled', true);
                void refreshSysProxyUI();
            }
        } catch (_) {
            // Non-critical: periodic sync will retry
        }
    })();

    _unifiedSyncInterval = setInterval(() => {
        void unifiedSyncTick(Date.now());
    }, 10000);
}

export function stopUnifiedSync() {
    if (_unifiedSyncInterval) {
        clearInterval(_unifiedSyncInterval);
        _unifiedSyncInterval = null;
    }
}

// 每 10 秒那一轮。
//  - 不重入:上一轮没回来,这一轮直接跳过(macOS 上查状态曾经要串行起几十个 networksetup,
//    一轮超过 10 秒,setInterval 照发不误 ⇒ 一轮叠一轮,主线程从此没有空闲)。
//  - 自动恢复限频:「标记在、系统里没开」时 60 秒内最多恢复一次;连续 3 次恢复后系统里仍没开
//    就停手并记一条警告(原来每 10 秒无条件重设一次,恢复不生效时永远循环)。
//    系统里重新看到「开着」、或用户关掉代理(标记没了)就清零,下次照常恢复。
export const AUTO_RESTORE_MIN_INTERVAL_MS = 60_000;
export const AUTO_RESTORE_MAX_ATTEMPTS = 3;

let _unifiedSyncBusy = false;
/** @type {{ lastAt: number, attempts: number, gaveUp: boolean }} */
const _autoRestore = { lastAt: Number.NEGATIVE_INFINITY, attempts: 0, gaveUp: false };

/** @param {number} now */
function noteAutoRestore(now) {
    _autoRestore.lastAt = now;
    _autoRestore.attempts += 1;
}

/**
 * 这一轮要不要自动恢复(并在决定恢复时记一次)。
 *
 * @param {{ state?: string, enabled?: boolean } | null | undefined} status
 * @param {number} now
 * @returns {boolean}
 */
function takeAutoRestoreTurn(status, now) {
    const ownedButOff = status?.state === 'owned' && !status?.enabled;
    if (!ownedButOff) {
        // 系统里开着(恢复生效了 / 本来就好)或标记已不在(用户关了):清零。
        _autoRestore.attempts = 0;
        _autoRestore.gaveUp = false;
        return false;
    }
    if (_autoRestore.gaveUp || now - _autoRestore.lastAt < AUTO_RESTORE_MIN_INTERVAL_MS) return false;
    if (_autoRestore.attempts >= AUTO_RESTORE_MAX_ATTEMPTS) {
        _autoRestore.gaveUp = true;
        trayLogger.warn(
            `System proxy still off after ${AUTO_RESTORE_MAX_ATTEMPTS} automatic restores; ` +
                'stopped retrying until it is seen on again or toggled by the user',
        );
        return false;
    }
    noteAutoRestore(now);
    return true;
}

/**
 * @param {number} now
 * @returns {Promise<void>}
 */
export async function unifiedSyncTick(now) {
    if (_unifiedSyncBusy) return;
    _unifiedSyncBusy = true;
    try {
        const [proxyStatus, actualMode] = await Promise.all([
            invoke(COMMANDS.GET_SYS_PROXY_STATUS),
            invoke(COMMANDS.GET_TRAY_STATUS),
        ]);
        const realSysProxyState = proxyStatus?.state === 'owned';

        if (realSysProxyState !== appStore.get('isSysProxyEnabled')) {
            appStore.set('isSysProxyEnabled', realSysProxyState);
            void refreshSysProxyUI();
        }

        // Guard: if we own the proxy but it was disabled externally, restore it (rate-limited)
        if (takeAutoRestoreTurn(proxyStatus, now)) {
            try {
                await invoke(COMMANDS.RESTORE_SYS_PROXY);
                appStore.set('isSysProxyEnabled', true);
                void refreshSysProxyUI();
            } catch (restoreErr) {
                trayLogger.error('Failed to restore system proxy', restoreErr);
            }
        }

        let expectedMode;
        if (appStore.get('isTunEnabled')) expectedMode = 'tun';
        else if (realSysProxyState) expectedMode = 'sysproxy';
        else expectedMode = 'default';

        if (actualMode !== expectedMode) {
            await updateTrayStatus();
        }
    } catch (e) {
        trayLogger.error('Unified sync error', e);
    } finally {
        _unifiedSyncBusy = false;
    }
}

// --- Proxy env var generation ---

/**
 * Detect the default shell format based on the current platform.
 * @returns {string} Shell format key: bash, cmd, powershell, fish, nushell
 */
export function detectDefaultShellFormat() {
    return isWindows() ? 'powershell' : 'bash';
}

/**
 * Resolve the effective shell format from the user's setting.
 * Falls back to platform detection if the stored value is empty or invalid.
 * @param {string} format - Format from settings
 * @returns {string} Resolved format key
 */
export function resolveEnvFormat(format) {
    const validFormats = ['bash', 'fish', 'cmd', 'powershell', 'nushell'];
    if (format && validFormats.includes(format)) return format;
    return detectDefaultShellFormat();
}

/**
 * Generate proxy environment variable strings for various shell formats.
 * @param {string} format - Shell format: bash, fish, cmd, powershell, nushell
 * @param {number} port - Proxy port number
 * @returns {string} Formatted env var string ready to copy
 */
export function generateProxyEnvVars(format, port = 7890) {
    const proxy = `http://127.0.0.1:${port}`;
    switch (format) {
        case 'bash':
            return `export https_proxy=${proxy} http_proxy=${proxy} all_proxy=${proxy}`;
        case 'fish':
            return `set -x http_proxy ${proxy}; set -x https_proxy ${proxy}; set -x all_proxy ${proxy}`;
        case 'cmd':
            return `set http_proxy=${proxy}\r\nset https_proxy=${proxy}\r\nset all_proxy=${proxy}`;
        case 'powershell':
            return `$env:HTTP_PROXY="${proxy}"; $env:HTTPS_PROXY="${proxy}"; $env:ALL_PROXY="${proxy}"`;
        case 'nushell':
            return `$env.HTTP_PROXY = "${proxy}"; $env.HTTPS_PROXY = "${proxy}"; $env.ALL_PROXY = "${proxy}"`;
        default:
            return `export https_proxy=${proxy} http_proxy=${proxy} all_proxy=${proxy}`;
    }
}

/**
 * Copy text to clipboard with fallback for environments without clipboard API.
 *
 * Moved to `utils/clipboard.js` so views can copy without importing this module; re-exported
 * here because `settings.js` and `settings/subscriptions.js` dynamically import it from tray.
 */
export { copyToClipboard } from '../utils/clipboard.js';
