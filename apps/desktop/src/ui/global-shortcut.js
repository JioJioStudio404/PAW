// @ts-check
/**
 * Global Shortcut handler module.
 *
 * Listens for `global-shortcut` events from the Rust backend
 * and executes the corresponding UI actions.
 */

import { listen, invoke } from '../api.js';
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { translations } from '../i18n.js';
import { updateSysProxyUI, setSystemProxy } from './sysproxy.js';
import { updateTrayStatus, updateTrayMenu } from './tray.js';
import { describeModeSwitchWarning, afterModeSwitch } from './modes.js';
import { appStore } from './state.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { apiLogger } from '../utils/logger.js';
import * as dialog from './overlay/dialog.js';
// ⛔ 只 import 事务本身,不 import「怎么切模式」的零件 ——
// `closeAllConnections` / `saveSetting` / `submitRuntimeIntent` 全部移除。
// 它们凑在一起就能在这里再拼一个「模式切换」出来,而那正是「同一件事三份真相」的来源。
import { switchProxyMode } from './lifecycle.js';   // 唯一入口
import { isMac as isMacPlatform } from './platform.js';

// ---------------------------------------------------------------------------
// Platform detection
// ---------------------------------------------------------------------------

const isMac = isMacPlatform();

/**
 * Convert a Tauri accelerator string to a display-friendly format.
 * On Mac: CmdOrCtrl → ⌘, Ctrl → ⌃, Alt → ⌥, Shift ⇧
 * On Windows/Linux: CmdOrCtrl → Ctrl, keep as-is
 * @param {string} accel
 * @returns {string}
 */
function formatAccelerator(accel) {
    if (!accel) return '';
    return accel
        .replace(/CmdOrCtrl/gi, isMac ? '⌘' : 'Ctrl')
        .replace(/Super/gi, 'Win')
        .replace(/Control/gi, isMac ? '⌃' : 'Ctrl')
        .replace(/Alt/gi, isMac ? '⌥' : 'Alt')
        .replace(/Shift/gi, isMac ? '⇧' : 'Shift')
        .replace(/Space/gi, '␣')
        .replace(/\bUp\b/gi, '↑')
        .replace(/\bDown\b/gi, '↓')
        .replace(/\bLeft\b/gi, '←')
        .replace(/\bRight\b/gi, '→');
}

/**
 * 能作为快捷键主键的物理键(`KeyboardEvent.code` 的写法;global-hotkey 都认)。字母、数字另行处理。
 */
const RECORDABLE_CODES = new Set([
    'Backquote', 'Backslash', 'BracketLeft', 'BracketRight', 'Comma', 'Equal', 'Minus', 'Period', 'Quote',
    'Semicolon', 'Slash', 'Backspace', 'Enter', 'Space', 'Tab', 'Delete', 'End', 'Home', 'Insert', 'PageDown',
    'PageUp', 'Escape', 'PrintScreen', 'ScrollLock', 'Pause', 'NumpadAdd', 'NumpadDecimal', 'NumpadDivide',
    'NumpadEnter', 'NumpadEqual', 'NumpadMultiply', 'NumpadSubtract',
]);
const ARROWS = /** @type {Record<string, string>} */ ({ ArrowUp: 'Up', ArrowDown: 'Down', ArrowLeft: 'Left', ArrowRight: 'Right' });

/**
 * 物理键 → accelerator 里的主键名;修饰键本身 / 不认识的键 ⇒ ''。
 * @param {string} code
 * @returns {string}
 */
function keyFromCode(code) {
    const letter = /^Key([A-Z])$/.exec(code);
    if (letter) return letter[1];
    const digit = /^Digit([0-9])$/.exec(code);
    if (digit) return digit[1];
    if (/^Numpad[0-9]$/.test(code)) return code;
    if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
    if (ARROWS[code]) return ARROWS[code];
    return RECORDABLE_CODES.has(code) ? code : '';
}

/**
 * Build a Tauri accelerator from a KeyboardEvent.
 *
 * ⭐ 按**物理键**(`e.code`)录,不按键入出来的字符(`e.key`)—— 以前 macOS 上 ⌥P 录成「π」、
 * 任何平台 Shift+1 录成「!」,存进去的组合根本注册不上。macOS 上 ⌘ 与 Control 分开记(以前都记成
 * `CmdOrCtrl`,按 ⌃P 存成 ⌘P);Windows / Linux 的 Ctrl 仍记 `CmdOrCtrl`,Win 键记 `Super`。
 * @param {{ ctrlKey: boolean, metaKey: boolean, shiftKey: boolean, altKey: boolean, code: string }} e
 * @param {boolean} [mac]
 * @returns {string} 没有主键时只含修饰键
 */
export function acceleratorFromEvent(e, mac = isMac) {
    const parts = [];
    if (mac) {
        if (e.metaKey) parts.push('CmdOrCtrl');
        if (e.ctrlKey) parts.push('Control');
    } else {
        if (e.ctrlKey) parts.push('CmdOrCtrl');
        if (e.metaKey) parts.push('Super');
    }
    if (e.shiftKey) parts.push('Shift');
    if (e.altKey) parts.push('Alt');
    const key = keyFromCode(e.code || '');
    if (key) parts.push(key);
    return parts.join('+');
}

/**
 * 录到的组合能不能用:至少一个修饰键 + 一个主键。
 * @param {string} accel
 */
function isCompleteAccelerator(accel) {
    const parts = accel.split('+');
    const last = parts[parts.length - 1] || '';
    return parts.length >= 2 && !['CmdOrCtrl', 'Control', 'Super', 'Shift', 'Alt'].includes(last);
}

// ---------------------------------------------------------------------------
// Supported actions registry
// ---------------------------------------------------------------------------

const SUPPORTED_ACTIONS = [
    { id: 'toggle-window', labelKey: 'shortcutToggleWindow' },
    { id: 'toggle-proxy', labelKey: 'shortcutToggleProxy' },
    { id: 'toggle-tun', labelKey: 'shortcutToggleTun' },
    { id: 'mode-rule', labelKey: 'shortcutModeRule' },
    { id: 'mode-global', labelKey: 'shortcutModeGlobal' },
    { id: 'mode-direct', labelKey: 'shortcutModeDirect' },
];

// ⭐ 默认**不占用任何**全局快捷键。以前默认注册 ⌘⇧Z(macOS 全系统的「重做」)与 ⌘⇧P —— 全局快捷键
//   会从所有应用手里抢走这两个组合。要用的人在设置里自己录。(用户自己设过的照旧保留。)
const DEFAULT_ACCELERATORS = /** @type {Record<string, string>} */ ({
    'toggle-window': '',
    'toggle-proxy': '',
    'toggle-tun': '',
    'mode-rule': '',
    'mode-global': '',
    'mode-direct': '',
});

// ---------------------------------------------------------------------------
// Enabled state
// ---------------------------------------------------------------------------

const SHORTCUTS_ENABLED_KEY = 'global_shortcuts_enabled';

function isShortcutsEnabled() {
    return localStorage.getItem(SHORTCUTS_ENABLED_KEY) !== 'false';
}

// ---------------------------------------------------------------------------
// Shortcut storage helpers
// ---------------------------------------------------------------------------

/**
 * 早期版本的默认快捷键。那时任何一次保存都把整张表(连同这两个默认值)写进 localStorage ——
 * 只要存过一次,就一直占着 ⌘⇧Z / ⌘⇧P,像是用户自己选的,F6「默认不占用」到不了这些人。
 */
const LEGACY_DEFAULT_ACCELERATORS = Object.freeze({
    'toggle-window': 'CmdOrCtrl+Shift+Z',
    'toggle-proxy': 'CmdOrCtrl+Shift+P',
});
const SHORTCUTS_MIGRATED_KEY = 'custom_shortcuts_doc177';

/**
 * ⭐ 一次性迁移 —— 存着的值**等于旧默认值**的当作没设过(新默认是空)。
 * 真心选了同一组键的人分不出来,代价是重新录一次;反过来不迁移,所有存过一次的人都一直被占着键。
 */
export function migrateLegacyShortcutDefaults() {
    try {
        if (localStorage.getItem(SHORTCUTS_MIGRATED_KEY) === '1') return;
        const raw = localStorage.getItem('custom_shortcuts');
        const saved = raw ? JSON.parse(raw) : null;
        if (saved && typeof saved === 'object') {
            let changed = false;
            for (const [action, legacy] of Object.entries(LEGACY_DEFAULT_ACCELERATORS)) {
                if (saved[action] === legacy) {
                    delete saved[action];
                    changed = true;
                }
            }
            if (changed) localStorage.setItem('custom_shortcuts', JSON.stringify(saved));
        }
        localStorage.setItem(SHORTCUTS_MIGRATED_KEY, '1');
    } catch {
        /* storage unavailable or corrupt — loadShortcuts falls back to the defaults */
    }
}

/**
 * @returns {Record<string, string>}
 */
function loadShortcuts() {
    migrateLegacyShortcutDefaults();
    try {
        const saved = JSON.parse(localStorage.getItem('custom_shortcuts') || '{}');
        const result = /** @type {Record<string, string>} */ ({});
        for (const a of SUPPORTED_ACTIONS) {
            // Use saved value if key exists (even if empty string = user cleared it)
            // Otherwise fall back to default
            if (a.id in saved) {
                result[a.id] = saved[a.id];
            } else {
                result[a.id] = DEFAULT_ACCELERATORS[a.id] || '';
            }
        }
        return result;
    } catch {
        const result = /** @type {Record<string, string>} */ ({});
        for (const a of SUPPORTED_ACTIONS) result[a.id] = DEFAULT_ACCELERATORS[a.id] || '';
        return result;
    }
}

function saveShortcuts(/** @type {string} */ action, /** @type {string} */ accelerator) {
    const shortcuts = loadShortcuts();
    shortcuts[action] = accelerator;
    localStorage.setItem('custom_shortcuts', JSON.stringify(shortcuts));
}

function _removeShortcut(/** @type {string} */ action) {
    const shortcuts = loadShortcuts();
    shortcuts[action] = '';
    localStorage.setItem('custom_shortcuts', JSON.stringify(shortcuts));
    try {
        invoke(COMMANDS.SHORTCUTS.UNREGISTER_SHORTCUT, { action }).catch(() => {});
    } catch { /* ignore */ }
}

function getTranslations(/** @type {string} */ lang) {
    const all = /** @type {any} */ (translations);
    return all[lang] || all.en || {};
}

function getActionLabel(/** @type {string} */ actionId, /** @type {Record<string, string>} */ t) {
    const found = SUPPORTED_ACTIONS.find(a => a.id === actionId);
    if (found) return t[found.labelKey] || found.id;
    return actionId;
}

// ---------------------------------------------------------------------------
// Register / unregister shortcuts
// ---------------------------------------------------------------------------

export async function registerDefaultShortcuts() {
    if (!isShortcutsEnabled()) return;
    const shortcuts = loadShortcuts();
    for (const [action, accelerator] of Object.entries(shortcuts)) {
        if (!accelerator) continue;
        try {
            await invoke(COMMANDS.SHORTCUTS.REGISTER_SHORTCUT, { action, accelerator });
        } catch (err) {
            apiLogger.warn(`[GlobalShortcut] Failed to register ${action}:`, err);
        }
    }
}

/**
 * 「恢复默认」—— 注销当前所有快捷键,清掉自定义与启用开关,再按默认重新注册。
 * (快捷键存在 localStorage,后端的恢复默认够不着。)
 */
export async function resetShortcutsToDefaults() {
    const current = loadShortcuts();
    for (const action of Object.keys(current)) {
        try { await invoke(COMMANDS.SHORTCUTS.UNREGISTER_SHORTCUT, { action }).catch(() => {}); } catch { /* ignore */ }
    }
    localStorage.removeItem('custom_shortcuts');
    localStorage.removeItem(SHORTCUTS_ENABLED_KEY);
    await registerDefaultShortcuts();
}

export async function setShortcutsEnabled(/** @type {boolean} */ enabled) {
    localStorage.setItem(SHORTCUTS_ENABLED_KEY, enabled ? 'true' : 'false');
    if (!enabled) {
        const shortcuts = loadShortcuts();
        for (const action of Object.keys(shortcuts)) {
            try { await invoke(COMMANDS.SHORTCUTS.UNREGISTER_SHORTCUT, { action }).catch(() => {}); } catch { /* ignore */ }
        }
    } else {
        await registerDefaultShortcuts();
    }
}

// ---------------------------------------------------------------------------
// Shortcut settings modal UI
// ---------------------------------------------------------------------------

export function initShortcutSettings() {
    const openBtn = /** @type {HTMLButtonElement|null} */ (document.getElementById('open-shortcut-settings-btn'));
    if (!openBtn) return;
    openBtn.addEventListener('click', () => openShortcutModal());
    // ⭐ Linux Wayland 会话里全局快捷键注册「成功」却从不触发 —— 行置灰并说明,而不是让人录了白录。
    void invoke(COMMANDS.SHORTCUTS.SUPPORTED).then((supported) => {
        if (supported !== false) return;
        openBtn.disabled = true;
        openBtn.classList.add('opacity-50', 'cursor-not-allowed');
        document.getElementById('shortcut-unsupported-hint')?.classList.remove('hidden');
    }).catch(() => { /* 查不到就照常可用 */ });
}

/**
 * ⭐ 快捷键面板**固定列出全部动作**,每行「动作名 + 录键框 + 清除」(同 Clash Verge Rev)。
 *
 * 以前是「+ 添加快捷键 → 选动作 → 录键 → 保存」,列表只画设了键的动作;默认改成不占用之后,
 * 打开面板就是空列表 —— 两条分隔线夹着一块空白(1.19.0 装机反馈)。固定列表没有空状态,也少了两步。
 */
function openShortcutModal() {
    const lang = localStorage.getItem('lang') || 'en';
    const t = getTranslations(lang);

    dialog.open({
        title: t.globalShortcut || 'Global Shortcuts',
        size: 'md',
        showClose: true,
        body: (bodyEl) => {
            const enabled = isShortcutsEnabled();
            // eslint-disable-next-line no-unsanitized/property -- i18n translation keys + static markup only
            bodyEl.innerHTML = `
                <div class="flex flex-col gap-3">
                    <div class="flex items-center justify-between py-1">
                        <span class="text-xs text-[var(--text-tertiary)]">${t.enableGlobalShortcuts || 'Enable Global Shortcuts'}</span>
                        <label class="ios-switch">
                            <input type="checkbox" id="shortcut-enable-toggle" ${enabled ? 'checked' : ''} />
                            <span class="switch-slider"></span>
                        </label>
                    </div>
                    <div class="h-px bg-[var(--jiojiopaw-bg-muted)]"></div>
                    <div id="shortcut-list" class="flex flex-col gap-2"></div>
                </div>
            `;

            const enableToggle = /** @type {HTMLInputElement|null} */ (bodyEl.querySelector('#shortcut-enable-toggle'));
            const shortcutList = /** @type {HTMLElement|null} */ (bodyEl.querySelector('#shortcut-list'));
            if (!shortcutList) return;
            const dim = (/** @type {boolean} */ on) => {
                shortcutList.style.opacity = on ? '1' : '0.4';
                shortcutList.style.pointerEvents = on ? 'auto' : 'none';
            };
            enableToggle?.addEventListener('change', async () => {
                await setShortcutsEnabled(enableToggle.checked);
                dim(enableToggle.checked);
            });
            dim(enabled);
            renderShortcutList(t, shortcutList);
        },
        actions: [
            { label: t.done || 'Done', variant: 'ghost', value: 'done' },
        ],
    });
}

/**
 * 每个支持的动作一行,顺序固定(与 {@link SUPPORTED_ACTIONS} 一致)。
 * @param {Record<string, string>} t @param {HTMLElement} list
 */
function renderShortcutList(t, list) {
    const shortcuts = loadShortcuts();
    list.replaceChildren(...SUPPORTED_ACTIONS.map((a) => shortcutRow(t, a.id, shortcuts[a.id] || '')));
}

/**
 * 一行:动作名 + 录键框 + 清除。点录键框后按下组合键即保存(不再有单独的「保存」);
 * 与别的动作撞键 ⇒ 就地说明、不保存;Esc 取消录制。
 * @param {Record<string, string>} t @param {string} actionId @param {string} accelerator
 * @returns {HTMLElement}
 */
function shortcutRow(t, actionId, accelerator) {
    let current = accelerator;
    const row = document.createElement('div');
    row.className = 'flex flex-col gap-1';
    row.dataset.action = actionId;

    const line = document.createElement('div');
    line.className = 'flex items-center gap-3';
    const label = document.createElement('span');
    label.className = 'flex-1 min-w-0 truncate text-xs text-[var(--text-secondary)]';
    label.textContent = getActionLabel(actionId, t);

    const keyInput = document.createElement('input');
    keyInput.type = 'text';
    // 输入框用输入框的公共类(以前借下拉框的 .select-common);宽度是布局,写在 style 上。
    keyInput.className = 'input-common text-center cursor-pointer';
    keyInput.style.width = '10rem';
    keyInput.readOnly = true;
    keyInput.dataset.shortcutKey = actionId;
    keyInput.setAttribute('aria-label', label.textContent);

    const clearBtn = document.createElement('button');
    clearBtn.type = 'button';
    clearBtn.className = 'text-[var(--text-muted)] hover:text-rose-400 transition-colors p-1';
    clearBtn.title = t.shortcutClear || 'Clear';
    clearBtn.innerHTML = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M18 6L6 18M6 6l12 12"/></svg>';

    const note = document.createElement('div');
    note.className = 'dialog-field-error text-right';
    note.hidden = true;
    const setNote = (/** @type {string} */ message) => { note.textContent = message; note.hidden = !message; };

    const paint = () => {
        keyInput.value = current ? formatAccelerator(current) : '';
        keyInput.placeholder = t.shortcutNotSet || 'Not set';
        clearBtn.style.visibility = current ? 'visible' : 'hidden';
    };

    /** @param {string} accel */
    const commit = async (accel) => {
        const taken = SUPPORTED_ACTIONS.find((a) => a.id !== actionId && loadShortcuts()[a.id] === accel);
        if (taken) {
            setNote((t.shortcutConflict || 'Already used by "{action}"').replace('{action}', getActionLabel(taken.id, t)));
            paint();
            return;
        }
        try {
            if (isShortcutsEnabled()) {
                await invoke(COMMANDS.SHORTCUTS.REGISTER_SHORTCUT, { action: actionId, accelerator: accel });
            }
            saveShortcuts(actionId, accel);
            current = accel;
            setNote('');
        } catch (err) {
            showNotification(withDetail(t.shortcutFailed || 'Failed to save shortcut', err), 'error');
        }
        paint();
    };

    keyInput.addEventListener('focus', () => {
        setNote('');
        keyInput.value = '';
        keyInput.placeholder = t.pressKeys || 'Press keys...';
    });
    keyInput.addEventListener('blur', paint);
    keyInput.addEventListener('keydown', (e) => {
        e.preventDefault();
        e.stopPropagation();
        if (e.key === 'Escape') { keyInput.blur(); return; }
        const accel = acceleratorFromEvent(e);
        if (isCompleteAccelerator(accel)) {
            keyInput.blur();
            if (accel !== current) void commit(accel);
        }
    });
    clearBtn.addEventListener('click', async () => {
        try { await invoke(COMMANDS.SHORTCUTS.UNREGISTER_SHORTCUT, { action: actionId }); } catch { /* 没注册过 */ }
        saveShortcuts(actionId, '');
        current = '';
        setNote('');
        paint();
    });

    line.append(label, keyInput, clearBtn);
    row.append(line, note);
    paint();
    return row;
}

// ---------------------------------------------------------------------------
// Event listener for global shortcuts
// ---------------------------------------------------------------------------

/**
 * 执行一个快捷键动作。「显示 / 隐藏窗口」由 Rust 直接处理(轻量模式下网页已经不在),不会到这里。
 * @param {string} action
 */
async function runShortcutAction(action) {
    if (!isShortcutsEnabled()) return;
    switch (action) {
        case 'toggle-proxy': await toggleProxy(); break;
        case 'toggle-tun': await toggleTun(); break;
        case 'mode-rule': await switchMode('rule'); break;
        case 'mode-global': await switchMode('global'); break;
        case 'mode-direct': await switchMode('direct'); break;
        default: apiLogger.warn(`[GlobalShortcut] Unknown action: ${action}`);
    }
}

export async function initGlobalShortcut() {
    return listen('global-shortcut', async (/** @type {{ payload: { action: string } }} */ event) => {
        await runShortcutAction(event.payload.action);
    });
}

/**
 * ⭐ 轻量模式下窗口不在时按的快捷键 —— Rust 先重建了窗口、把动作排了队;页面启动完在这里取走执行。
 */
export async function runPendingShortcutActions() {
    /** @type {string[]} */
    const pending = await invoke(COMMANDS.SHORTCUTS.TAKE_PENDING).catch(() => []);
    for (const action of Array.isArray(pending) ? pending : []) {
        await runShortcutAction(action);
    }
}

// ---------------------------------------------------------------------------
// Shortcut actions (with rate protection)
// ---------------------------------------------------------------------------

/** Mutex lock to prevent concurrent toggle operations */
let _actionLock = false;

async function toggleProxy() {
    if (_actionLock) return;
    _actionLock = true;
    const lang = localStorage.getItem('lang') || 'en';
    const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[lang] || /** @type {any} */ (translations).en);
    try {
        const status = await invoke(COMMANDS.GET_SYS_PROXY_STATUS);
        const enable = status?.state !== 'owned';
        // ⭐ 与主界面开关同一个执行者 —— 端口只认 mixed/port(不再退到
        // socks-port / 7890),成功后记住偏好(以前快捷键切了不存,下次启动按旧偏好回放)。
        const result = await setSystemProxy(enable);
        if (!result.ok) {
            if (result.reason === 'no-port') {
                showNotification(t.sysProxyNoHttpPort || 'System proxy needs an available HTTP/Mixed port.', 'error');
            } else {
                throw result.error;
            }
        } else if (enable) {
            showNotification(t.proxyActive || 'System proxy enabled', 'success');
        } else {
            showNotification(t.proxyInactive || 'System proxy disabled', 'info');
        }
        // Update UI and tray after toggle (await UI update first so tray reads correct state)
        // 切换已经完成;刷新界面 / 托盘出错只记日志,不说成「系统代理切换失败」。
        try {
            await updateSysProxyUI();
            await updateTrayStatus();
        } catch (refreshErr) {
            apiLogger.warn('[GlobalShortcut] refresh after the system proxy toggle failed', refreshErr);
        }
        updateTrayMenu().catch(() => {});
    } catch (err) {
        showNotification(withDetail(t.sysProxyToggleFailed || 'Could not switch the system proxy', err), 'error');
    } finally {
        _actionLock = false;
    }
}

async function toggleTun() {
    if (_actionLock) return;
    if (appStore.get('isNetworkUpdating')) return;
    _actionLock = true;
    try {
        // Simulate clicking the TUN toggle to reuse the full TUN switch logic
        // (including macOS root auth, persistConfigChanges, closeAllConnections, UI/tray updates)
        const tunToggle = /** @type {HTMLInputElement|null} */ (document.getElementById('tun-proxy-toggle'));
        if (!tunToggle) {
            apiLogger.warn('[GlobalShortcut] TUN toggle element not found');
            return;
        }
        // Flip the checked state and dispatch change event to trigger tun.js handler
        tunToggle.checked = !tunToggle.checked;
        tunToggle.dispatchEvent(new Event('change', { bubbles: true }));
    } catch (err) {
        const lang = localStorage.getItem('lang') || 'en';
        const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[lang] || /** @type {any} */ (translations).en);
        showNotification(withDetail(t.tunToggleFailed || 'TUN toggle failed', err), 'error');
    } finally {
        _actionLock = false;
    }
}

async function switchMode(/** @type {string} */ mode) {
    if (_actionLock) return;
    _actionLock = true;
    const lang = localStorage.getItem('lang') || 'en';
    const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[lang] || /** @type {any} */ (translations).en);
    try {
        // ⭐ 与主界面、托盘**同一个执行者**。
        //
        // 上一版这里只有「持久化 + 提交意图 + 清连接」—— **没有节点继承**,
        // 所以用快捷键切到全局必然停在 DIRECT(GLOBAL 从来没被写过,实测 E10)。
        // 主界面有继承而这里没有,正是「同一件事三份真相」的活标本:每一份都缺了不同的一半。
        const receipt = await switchProxyMode(mode);
        // ⭐ §19 第 ⑦ 条:按 outcome **单一分支**报结果,不再「先报成功再报危险」。
        if (receipt?.outcome === 'superseded') return;   // 更新的一次点击会报它自己的结果
        // ⭐⭐ §35.1 W-1:判据是 `modeSwitched`,不是 outcome 的名字(§34.2)。
        if (receipt?.modeSwitched === false) {
            showNotification(withDetail(t.modeSwitchFailed || 'Mode switch failed', receipt.reason || ''), 'error');
            return;
        }
        const warning = describeModeSwitchWarning(receipt, t);
        if (warning) {
            showNotification(warning, 'error');
        } else {
            const modeNames = /** @type {Record<string, string>} */ ({ rule: t.modeRule || 'Rule', global: t.modeGlobal || 'Global', direct: t.modeDirect || 'Direct' });
            const label = modeNames[mode] || mode;
            showNotification((t.switchedToMode || 'Switched to {mode}').replace('{mode}', label), 'success');
        }
        // ⭐ §32.2 V-2:切后动作只有一份。上一版这里连缓存作废和 `syncCoreConfig` 都没有
        // —— 三个入口里缺得最多的一个(§31.2)。
        await afterModeSwitch(mode);
    } catch (err) {
        showNotification(withDetail(t.modeSwitchFailed || 'Mode switch failed', err), 'error');
    } finally {
        _actionLock = false;
    }
}
