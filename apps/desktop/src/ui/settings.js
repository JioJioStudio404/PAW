// @ts-check
/**
 * Settings page module.
 * Extracted from ui.js -- contains the entire settings initialization,
 * theme handling, config/subscription/tunnel management, fake client,
 * UWP exemption, DNS config, and advanced settings navigation.
 *
 * All dependencies are explicitly imported; no reliance on window globals
 * for cross-module state (except where the original code intentionally
 * uses window for Tauri event unlisten handles).
 */

import {
    invoke,
    listen,
    isAutoStartEnabled,
    enableAutoStart,
    disableAutoStart,
    openConfigFolder,
    setSecret,
    setBaseUrl,
    setApiMode,
    getApiMode,
} from '../api.js';
import { setWsSecret, setWsBaseUrl } from '../websocket.js';
import { translations, setLanguage, setI18nText, t as i18nT } from '../i18n.js';
import { debounce } from '../utils/debounce.js';
import { normalizeVersion } from '../utils/format.js';
import { settingsLogger } from '../utils/logger.js';
import { showNotification, showConfirmModal } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import * as dialog from './overlay/dialog.js';
import { applyTheme } from './theme.js';
import { appStore } from './state.js';
import { Bus, Events } from './events.js';
import { invalidateSettingsCache } from './cache.js';
import {
    RECHECK_AFTER_RESTART_MS, RECHECK_ON_OPEN_MS, shouldRecheck, updateRowState, UPDATE_TONE_COLOR,
} from './update-action-state.js';
import {
    CHECK_DELAY_MS, CHECK_INTERVAL_MS, EVT_APP_UPDATE_PROGRESS, appUpdateRowInput, appVersionParts, downloadPercent,
    isBusy,
} from './app-update-state.js';
import { submitRuntimeIntent } from './lifecycle.js';
import { repointSystemProxyIfOwned } from './sysproxy.js';
import { saveSetting, saveSettings } from './settings-helpers.js';
import { initNetworkOptim } from './network-optim.js';
import { brokenServiceReason, humanServiceError, isServiceOutdated, isServiceUsable, repairService, runServiceCommand } from './service-setup.js';
import { turnTunOffAndWait } from './tun.js';
import {
    DEFAULT_DNS_CONFIG,
    isValidIPv6,
    isValidDns,
    getDnsConfig,
    applyDnsRewrite,
    initDnsRewriteToggle,
} from './dns-shared.js';
import { toError } from '../types/guards.js';
import { COMMANDS } from '@jiojiopaw/shared';
import * as prism from './prism.js';

// The following modules have not yet been extracted from ui.js.
// We import them from ui.js for now; when they are extracted, these
// imports will be updated to point to their own files.
import { switchPage } from './navigation.js';
import { initCustomDropdown } from './dropdown.js';
import { applyRuntimeDrift } from './runtime-drift.js';
// 延迟超时设置项(对标 CVR 的 default_latency_timeout)。
import { adoptLatencyTimeoutMs, getLatencyTimeoutMs, normalizeLatencyTimeout, setLatencyTimeoutMs } from './latency-settings.js';
import { resetShortcutsToDefaults } from './global-shortcut.js';
import { syncCoreConfig, startSmartAutoTest, stopSmartAutoTest, setSmartAutoTestEnabled, getSmartAutoTestEnabled } from './proxies.js';

// Settings submodules
import { initThemeSettings } from './settings/theme.js';
import { initSkinPage } from './skin-page.js';
import { initTunnelSettings } from './settings/tunnels.js';
import { initSubscriptionSettings } from './settings/subscriptions.js';
import { initNodesPanel } from './settings/nodes.js';
import { initAboutPanel } from './settings/about.js';
import { initGuide } from './settings/guide.js';
import { portDialogInitialValues } from './settings/port-defaults.js';
import { applySmartFields, readSmartFields } from './settings/smart-config.js';
import { coreUpdatePartialMessage } from './settings/core-update-text.js';
import { addAppMessage } from '../modules/backend-events.js';
import { applyAdvancedOptionsVisibility } from './settings/advanced-options.js';
import { isLinux, isMac, isWindows } from './platform.js';
import { readTitle } from './tooltip.js';

/** @type {(() => void) | null} */
let _dropUnlisten = null;

// ---------------------------------------------------------------------------
//  Utility: extract a human-readable name from a subscription URL
// ---------------------------------------------------------------------------
/**
 * @param {string} url
 * @returns {string | null}
 */
function extractNameFromUrl(url) {
    try {
        const u = new URL(url);
        const name = u.searchParams.get('name') || u.searchParams.get('remark');
        if (name) return decodeURIComponent(name);
        if (u.hash) {
            const hash = u.hash.substring(1);
            if (hash.includes('remark=')) {
                return decodeURIComponent(hash.split('remark=')[1].split('&')[0]);
            }
            if (hash.length > 2 && !hash.includes('/')) return decodeURIComponent(hash);
        }
        const pathParts = u.pathname.split('/').filter(p => p.length > 0);
        if (pathParts.length > 0) {
            const last = pathParts[pathParts.length - 1];
            const base = last.split('.')[0];
            if (base.length > 2 && base !== 'config' && base !== 'clash') return base;
        }
        return u.hostname;
    } catch {
        return null;
    }
}

// ---------------------------------------------------------------------------
//  Copy Proxy Env Settings
// ---------------------------------------------------------------------------

/**
 * Initialize the "Copy Proxy Env" settings row:
 * - Copy button: copies env vars in the configured format
 * - Gear button: opens a modal to select the shell format
 */
function initCopyEnvSettings() {
    const copyBtn = document.getElementById('copy-env-btn');
    const formatBtn = document.getElementById('copy-env-format-btn');

    /** @type {() => Record<string, any>} */
    const getT = () => /** @type {any} */ (translations)[appStore.get('currentLang')] ?? {};

    // --- Copy button ---
    copyBtn?.addEventListener('click', async () => {
        try {
            // Clear any pending restore timeout to prevent text getting stuck
            if (copyBtn.dataset._copyTimeout) {
                clearTimeout(Number(copyBtn.dataset._copyTimeout));
                delete copyBtn.dataset._copyTimeout;
            }
            const settings = await invoke(COMMANDS.GET_SETTINGS);
            const { generateProxyEnvVars, copyToClipboard, resolveEnvFormat } = await import('./tray.js');
            const format = resolveEnvFormat(settings.copy_env_format);
            const { getConfig } = await import('../api.js');
            const currentConfig = /** @type {any} */ (await getConfig());
            // Only HTTP-capable ports (mixed / HTTP): a SOCKS port must never be
            // written into http(s)_proxy env vars, and 0 (= not listening, usually an
            // external port conflict) is unusable — same rule as the port-conflict badge.
            const httpPort = Number(currentConfig?.['mixed-port']) || Number(currentConfig?.port) || 0;
            if (!httpPort) {
                const tt = getT();
                showNotification(tt.sysProxyNoHttpPort || 'System proxy needs an available HTTP/Mixed port.', 'error');
                return;
            }
            const text = generateProxyEnvVars(format, httpPort);
            await copyToClipboard(text);
            const t = getT();
            // Visual feedback: briefly change button text (target span to preserve i18n)
            const textSpan = copyBtn.querySelector('span') || copyBtn;
            // Store original text only on first click (not during "Copied" state)
            if (!copyBtn.dataset._originalText) {
                copyBtn.dataset._originalText = textSpan.textContent || '';
            }
            textSpan.textContent = t.copyEnvCopied || 'Copied';
            copyBtn.style.color = 'var(--accent-primary, #6366f1)';
            const timeoutId = setTimeout(() => {
                textSpan.textContent = copyBtn.dataset._originalText || '';
                copyBtn.style.color = '';
                delete copyBtn.dataset._originalText;
                delete copyBtn.dataset._copyTimeout;
            }, 1500);
            copyBtn.dataset._copyTimeout = String(timeoutId);
        } catch (err) {
            settingsLogger.error('[copy-env] Failed to copy:', err);
        }
    });

    // --- Format selection modal (gear icon) ---
    // P2:直迁 dialog.open —— Shell 格式选择器(DOM 构建选项按钮,选中即以 format key resolve);
    // 原手写覆层(backdrop / 动画 / Escape / 单实例清理)全部由原语接管。
    formatBtn?.addEventListener('click', async () => {
        const t = getT();
        const settings = await invoke(COMMANDS.GET_SETTINGS);
        const { resolveEnvFormat: resolveEnvFormatImported } = await import('./tray.js');
        const currentFormat = resolveEnvFormatImported(settings.copy_env_format);

        const formats = [
            { key: 'bash', label: 'Bash / Zsh' },
            { key: 'fish', label: 'Fish' },
            { key: 'cmd', label: 'CMD' },
            { key: 'powershell', label: 'PowerShell' },
            { key: 'nushell', label: 'Nushell' },
        ];
        const CHECK_SVG = '<svg class="w-4 h-4 text-accent" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><polyline points="20 6 9 17 4 12"/></svg>';

        const selectedFormat = await dialog.open({
            title: t.copyEnvFormat || 'Shell Format',
            size: 'sm',
            body: (bodyEl, ctx) => {
                bodyEl.classList.add('space-y-1');
                for (const f of formats) {
                    const btn = document.createElement('button');
                    btn.type = 'button';
                    btn.className = 'w-full flex items-center justify-between px-3 py-2.5 rounded-lg text-left transition-colors hover:bg-[var(--jiojiopaw-bg-muted)]'
                        + (f.key === currentFormat ? ' bg-[var(--jiojiopaw-bg-muted)]' : '');
                    const span = document.createElement('span');
                    span.className = 'text-xs text-[var(--text-primary)]';
                    span.textContent = f.label;
                    btn.appendChild(span);
                    if (f.key === currentFormat) {
                        const check = document.createElement('span');
                        check.className = 'shrink-0';
                        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
                        check.innerHTML = CHECK_SVG;
                        btn.appendChild(check);
                    }
                    btn.onclick = () => ctx.close(f.key);
                    bodyEl.appendChild(btn);
                }
            },
        });
        if (!selectedFormat) return;
        try {
            await invoke(COMMANDS.PATCH_SETTINGS, { patch: { copy_env_format: selectedFormat } });
        } catch (err) {
            settingsLogger.error('[copy-env] Failed to save format:', err);
        }
    });
}

/**
 * ⭐ 全局互斥 `isNetworkUpdating` 为真时,这个按钮点了不会执行 —— 让它看起来也是如此:
 * 变灰、光标变成等待、悬停说明原因。只改外观,不碰 `disabled`(那由各行自己的状态逻辑管)。
 * @param {HTMLElement} btn
 */
function markBusyWhileNetworkUpdating(btn) {
    const sync = () => {
        const busy = appStore.get('isNetworkUpdating') === true;
        btn.classList.toggle('opacity-50', busy);
        btn.classList.toggle('cursor-wait', busy);
        if (busy) {
            // 原来的悬停说明(例如「已是最新」)先存起来,忙完还回去。
            if (btn.dataset.titleBeforeBusy === undefined) btn.dataset.titleBeforeBusy = readTitle(btn);
            btn.title = /** @type {any} */ (translations)[appStore.get('currentLang')]?.notifNetworkBusy
                || 'Another network operation is in progress — try again when it finishes.';
        } else if (btn.dataset.titleBeforeBusy !== undefined) {
            const before = btn.dataset.titleBeforeBusy;
            delete btn.dataset.titleBeforeBusy;
            if (before) btn.title = before;
            else btn.removeAttribute('title');
        }
    };
    appStore.subscribe('isNetworkUpdating', sync);
    sync();
}

// ---------------------------------------------------------------------------
//  initUwpExemption
// ---------------------------------------------------------------------------
export function initUwpExemption() {
    const exemptBtn = document.getElementById('exempt-uwp-btn');
    const spinner = document.getElementById('uwp-spinner');

    if (exemptBtn) {
        if (!isWindows()) {
            const container = document.getElementById('uwp-loopback-item');
            if (container) container.style.display = 'none';
        }

        // One-click → elevate & open the native UWP tool (enableLoopback.exe), aligning with CVR/CFW.
        // The UAC prompt + the tool's own GUI ARE the confirmation, so there is no in-app confirm
        // dialog (the old double-confirm is gone).
        markBusyWhileNetworkUpdating(exemptBtn);
        exemptBtn.onclick = async () => {
            // 以前在其它网络操作进行中静默返回,看起来像按钮坏了。
            if (appStore.get('isNetworkUpdating')) {
                showNotification(/** @type {any} */ (translations)[appStore.get('currentLang')]?.notifNetworkBusy || 'Another network operation is in progress — try again when it finishes.', 'info');
                return;
            }

            appStore.set('isNetworkUpdating', true);
            exemptBtn.classList.add('opacity-50', 'cursor-not-allowed');
            spinner?.classList.remove('hidden');

            try {
                await invoke(COMMANDS.EXEMPT_UWP_APPS);
                const t = /** @type {any} */ (/** @type {any} */ (translations)[appStore.get('currentLang')]);
                showNotification(t.notifUwpSuccess || 'UWP loopback tool opened — tick the apps to allow in the window.', 'success');
            } catch (err) {
                const error = toError(err);
                // UAC declined is a normal user choice, not a failure — swallow it silently.
                if (String(error).includes('cancelled')) return;
                const t = /** @type {any} */ (/** @type {any} */ (translations)[appStore.get('currentLang')]);
                showNotification(withDetail(t.notifUwpFailed || 'Failed', error), 'error');
            } finally {
                appStore.set('isNetworkUpdating', false);
                exemptBtn.classList.remove('opacity-50', 'cursor-not-allowed');
                spinner?.classList.add('hidden');
            }
        };
    }
}

// ---------------------------------------------------------------------------
//  initServiceMode —「系统组件(TUN 用)」:状态 / 修复 / 卸载。
//  ⭐ 10-02 定案「要用 TUN 就装服务」⇒ 安装的入口统一在 TUN 开关
//  (`service-setup.js`),这里不再放「安装」按钮:没装时只说「开启 TUN 时自动安装」;
//  在跑 ⇒ 卸载;装了但不可用 ⇒ 修复(+ 卸载)。Windows / macOS 才有;其它平台自隐藏。
// ---------------------------------------------------------------------------
export function initServiceMode() {
    const item = document.getElementById('svc-mode-item');
    const statusRaw = document.getElementById('svc-mode-status');
    const btnRaw = /** @type {HTMLButtonElement | null} */ (document.getElementById('svc-mode-btn'));
    const labelRaw = document.getElementById('svc-mode-btn-label');
    const uninstallRaw = /** @type {HTMLButtonElement | null} */ (document.getElementById('svc-mode-uninstall-btn'));
    const spinner = document.getElementById('svc-mode-spinner');
    const dot = document.getElementById('svc-mode-dot');
    if (!item || !btnRaw || !statusRaw || !labelRaw || !uninstallRaw) return;
    // Narrowed non-null captures for use inside the nested closures below (ts-check).
    const btn = btnRaw;
    const statusEl = statusRaw;
    const label = labelRaw;
    const uninstallBtn = uninstallRaw;

    const mac = isMac();
    if (!isWindows() && !mac) {
        item.style.display = 'none';
        return;
    }

    const t = () => /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
    /** @type {'none' | 'uninstall' | 'repair'} */
    let action = 'none';
    let busy = false;

    // 缺陷 A:状态文字与按钮文案都必须连 `data-i18n` 一起改(`applyTranslations()` 会按
    // `data-i18n` 无条件覆写 textContent;按钮文案与 `action` 脱钩 ⇒ 点「安装」执行卸载)。
    /**
     * @param {string} key i18n key
     * @param {string} fallback text used when the key is missing
     */
    const setStatus = (key, fallback) => setI18nText(statusEl, key, fallback);
    /**
     * 按钮文案与 `action` 必须同时设置。`none` ⇒ 主按钮隐藏(没装时安装入口在 TUN 开关)。
     * @param {'none' | 'uninstall' | 'repair'} next
     * @param {string} key i18n key
     * @param {string} fallback 该 key 缺失时的兜底文案
     */
    const setAction = (next, key, fallback) => {
        action = next;
        btn.hidden = next === 'none';
        setI18nText(label, key, fallback);
    };

    /**
     * Recolor the status dot and toggle its healthy breathing halo.
     * @param {string} color CSS color (a semantic token var) for the dot
     * @param {boolean} pulse whether the expanding halo animates (healthy/running only)
     */
    const setDot = (color, pulse) => {
        if (!dot) return;
        dot.style.color = color;
        dot.classList.toggle('svc-dot--pulse', pulse);
    };

    /** @param {boolean} on */
    function setBusy(on) {
        busy = on;
        for (const b of [btn, uninstallBtn]) {
            b.classList.toggle('opacity-50', on);
            b.classList.toggle('cursor-not-allowed', on);
        }
        spinner?.classList.toggle('hidden', !on);
    }

    async function refresh() {
        setStatus('serviceStatusChecking', 'Checking…');
        statusEl.removeAttribute('title');
        setDot('var(--text-muted)', false);
        uninstallBtn.hidden = true;
        let s;
        try {
            s = await invoke(COMMANDS.SERVICE.STATUS);
        } catch (err) {
            // 查询失败 ≠ 没装(以前这里伪造一个「未安装」)。
            s = { installed: false, running: false, compatible: null, query_error: String(err) };
        }
        const status = /** @type {any} */ (s || {});
        if (status.query_error) {
            setAction('none', 'serviceUninstall', 'Uninstall');
            setStatus('serviceStatusUnknown', 'Status unavailable');
            statusEl.title = String(status.query_error);
            setDot('var(--jiojiopaw-color-warning)', false);
        } else if (!status.installed) {
            setAction('none', 'serviceUninstall', 'Uninstall');
            setStatus('serviceStatusNotInstalled', 'Not installed · installs when you turn TUN on');
            setDot('var(--text-muted)', false);
        } else if (isServiceUsable(status)) {
            setAction('uninstall', 'serviceUninstall', 'Uninstall');
            setStatus('serviceStatusRunning', 'Running');
            setDot('var(--jiojiopaw-color-success)', true);
        } else {
            // 装了但不可用:修复是主动作,卸载作为第二个按钮;原因放在悬停提示里(状态文字受 data-i18n 管)。
            setAction('repair', 'systemComponentRepair', 'Repair');
            // 残留(上次卸载不完整)单独说,修复按钮照旧是主动作。
            if (status.leftover === true) setStatus('systemComponentLeftover', 'Left over · needs repair');
            // 旧一代 —— 能用,但版本低于当前程序;修复即更新。
            else if (isServiceOutdated(status)) setStatus('systemComponentOutdated', 'Update required');
            else setStatus('systemComponentNeedsRepair', 'Needs repair');
            statusEl.title = brokenServiceReason(status, t());
            setDot('var(--jiojiopaw-color-warning)', false);
            uninstallBtn.hidden = false;
        }
    }

    async function uninstall() {
        const tt = t();
        // ⭐ TUN 正经由系统组件运行时直接卸载 ⇒ 内核随服务一起没了、路由还指着已经消失的 TUN 网卡,
        //   断网且没有任何恢复。现在先走 TUN 开关自己的关闭流程,关掉了再卸。
        const tunViaService = appStore.get('isTunEnabled') === true && getApiMode() === 'service';
        const desc = mac
            ? (tt.serviceUninstallDescMac || 'Removes the system component. The next time you turn TUN on, you will be asked to install it again. You will be asked for your password once.')
            : (tt.serviceUninstallDesc || 'Removes the system component. The next time you turn TUN on, you will be asked to install it again. A UAC prompt will appear once.');
        const ok = await showConfirmModal(
            tt.serviceUninstallTitle || 'Uninstall the system component',
            tunViaService
                ? `${tt.serviceUninstallTunFirst || 'TUN is currently running through the system component — it will be turned off first.'}\n${desc}`
                : desc,
        );
        if (!ok) return;
        setBusy(true);
        if (tunViaService && !(await turnTunOffAndWait())) {
            showNotification(tt.serviceUninstallTunOffFailed || 'TUN could not be turned off, so the system component was not uninstalled.', 'error');
            return;
        }
        // ⭐ macOS 装了组件后,内核在 TUN 关着时**也**由组件运行(Rust `uses_service`)
        //   ⇒ 卸载会把内核一起带走,系统代理指向死端口 —— 断网直到重启 PAW。
        //   在关 TUN **之后**判断:Windows 关了 TUN 内核已回到应用侧,不必再重启(否则多断一次)。
        const coreViaService = getApiMode() === 'service';
        if (await runServiceCommand(COMMANDS.SERVICE.UNINSTALL)) {
            showNotification(tt.serviceUninstalled || 'System component uninstalled.', 'success');
            if (coreViaService) {
                try {
                    await submitRuntimeIntent('user_restart');
                } catch (err) {
                    showNotification(withDetail(tt.serviceUninstallCoreRestartFailed || 'The system component was removed, but the core could not be restarted', err), 'error');
                }
            }
        }
    }

    async function repair() {
        const tt = t();
        const ok = await showConfirmModal(
            tt.systemComponentRepairTitle || 'Repair the system component',
            mac
                ? (tt.systemComponentRepairDescMac || 'It will be installed again (one password prompt).')
                : (tt.systemComponentRepairDesc || 'It will be removed and installed again (one UAC prompt).')
        );
        if (!ok) return;
        setBusy(true);
        if (await repairService(mac)) {
            showNotification(tt.systemComponentRepaired || 'System component repaired.', 'success');
        }
    }

    /** @param {() => Promise<void>} run */
    const guarded = (run) => async () => {
        if (busy) return;
        try {
            await run();
        } catch (e) {
            // 后端报错带着机器前缀与系统给的原因 —— 前缀去掉,原因原样留下(阶段 A)。
            showNotification(withDetail(t().serviceActionFailed || 'Service action failed', humanServiceError(e)), 'error');
        } finally {
            setBusy(false);
            await refresh();
        }
    };

    btn.onclick = guarded(async () => {
        if (action === 'uninstall') await uninstall();
        else if (action === 'repair') await repair();
    });
    uninstallBtn.onclick = guarded(uninstall);

    // ⭐ 以前只在启动时查一次 —— 经 TUN 开关装好系统组件之后,这一行仍写着「未安装」。
    //   现在:打开「系统与兼容」子页时、TUN 开关变化后都重查(操作进行中不打断)。
    Bus.on(Events.SETTINGS_PANEL_SHOWN, (/** @type {unknown} */ key) => {
        if (key === 'settingsSystemCompatibility' && !busy) void refresh();
    });
    appStore.subscribe('isTunEnabled', () => { if (!busy) void refresh(); });

    refresh();
}

// ---------------------------------------------------------------------------
//  initLinuxTunPermission —— Linux 的 TUN 授权(内核 capability + polkit 规则)。
//  以前授权一次永久生效、界面上撤不掉;更新内核会换掉内核文件、授权随之丢失,界面却无从得知。
// ---------------------------------------------------------------------------
export function initLinuxTunPermission() {
    if (!isLinux()) return;
    const statusEl = document.getElementById('linux-tun-perm-status');
    const revokeBtn = /** @type {HTMLButtonElement|null} */ (document.getElementById('linux-tun-perm-revoke-btn'));
    if (!statusEl || !revokeBtn) return;
    const t = () => /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
    let busy = false;

    async function refresh() {
        // 两项都可能是 null = 不知道 —— `polkit_rule` 读不了规则目录(有的发行版是 0700),
        // `core_caps` 是 getcap 一个都跑不起来。
        /** @type {{ core_caps: boolean | null, polkit_rule: boolean | null } | null} */
        const state = await invoke(COMMANDS.LINUX_TUN_PERMISSION_STATUS).catch(() => null);
        if (!statusEl || !revokeBtn) return;
        const caps = state?.core_caps;
        const polkit = state?.polkit_rule;
        const granted = !!state && (caps === true || polkit === true);
        const key = !state ? 'serviceStatusUnknown'
            : caps === true && polkit === true ? 'linuxTunPermissionGranted'
            : caps === true && polkit === null ? 'linuxTunPermissionGrantedRuleUnknown'
            : granted ? 'linuxTunPermissionPartial'
            : caps === false ? 'linuxTunPermissionNone'
            : 'serviceStatusUnknown';
        const fallback = /** @type {Record<string, string>} */ ({
            serviceStatusUnknown: 'Status unavailable',
            linuxTunPermissionGranted: 'Granted',
            linuxTunPermissionGrantedRuleUnknown: 'Granted (the polkit rule could not be checked)',
            linuxTunPermissionPartial: 'Incomplete — grants again when you turn TUN on',
            linuxTunPermissionNone: 'Not granted · asked when you turn TUN on',
        })[key];
        setI18nText(statusEl, key, fallback);
        // 只在确知有东西可撤时给「撤销」—— 以前规则状态不知道时也给,与旁边写的「未授权」自相矛盾。
        revokeBtn.hidden = !granted;
    }

    revokeBtn.onclick = async () => {
        if (busy) return;
        const tt = t();
        const tunOn = appStore.get('isTunEnabled') === true;
        const ok = await showConfirmModal(
            tt.linuxTunPermissionRevokeTitle || 'Revoke the TUN authorization',
            `${tunOn ? `${tt.linuxTunPermissionRevokeTunFirst || 'TUN is on — it will be turned off first.'}\n` : ''}`
                + (tt.linuxTunPermissionRevokeDesc || 'Removes the network capability from the core and the polkit rule. The next time you turn TUN on, you will be asked to authorize again.'),
        );
        if (!ok) return;
        busy = true;
        revokeBtn.disabled = true;
        try {
            if (tunOn && !(await turnTunOffAndWait())) {
                showNotification(tt.linuxTunPermissionRevokeTunOffFailed || 'TUN could not be turned off, so the authorization was not revoked.', 'error');
                return;
            }
            await invoke(COMMANDS.REVOKE_LINUX_TUN_PERMISSION);
            showNotification(tt.linuxTunPermissionRevoked || 'TUN authorization revoked.', 'success');
        } catch (err) {
            if (String(err) !== 'canceled') {
                showNotification(withDetail(tt.linuxTunPermissionRevokeFailed || 'Could not revoke the TUN authorization', err), 'error');
            }
        } finally {
            busy = false;
            revokeBtn.disabled = false;
            await refresh();
        }
    };

    Bus.on(Events.SETTINGS_PANEL_SHOWN, (/** @type {unknown} */ key) => {
        if (key === 'settingsSystemCompatibility' && !busy) void refresh();
    });
    appStore.subscribe('isTunEnabled', () => { if (!busy) void refresh(); });
    void refresh();
}

/**
 * ⭐ Linux 上更新内核会换掉内核文件,`setcap` 给的权限随旧文件一起没了 —— TUN 开着时内核起不来 TUN,
 * 界面却仍显示开着。更新完立刻查;丢了就提示重新授权(一次密码框)并按 TUN 重启内核。
 * @param {Record<string, string>} t
 */
async function reauthorizeLinuxTunAfterCoreUpdate(t) {
    if (!isLinux() || appStore.get('isTunEnabled') !== true) return;
    /** @type {{ core_caps: boolean | null } | null} */
    const state = await invoke(COMMANDS.LINUX_TUN_PERMISSION_STATUS).catch(() => null);
    // 只在确知「没有」时提示重新授权(`null` = 查不了,不打扰)
    if (!state || state.core_caps !== false) return;
    const ok = await showConfirmModal(
        t.linuxTunPermissionLostTitle || 'TUN needs authorization again',
        t.linuxTunPermissionLostDesc || 'The core was replaced by the update, and its network capability went with the old file. TUN cannot work until you authorize again (one password prompt).',
    );
    if (!ok) {
        showNotification(t.linuxTunPermissionLostLater || 'TUN is not working until you authorize again — turn TUN off and on to be asked.', 'warning');
        return;
    }
    try {
        await invoke(COMMANDS.GRANT_LINUX_PERMISSION);
        await submitRuntimeIntent('tun_toggled');
    } catch (err) {
        if (String(err) !== 'canceled') showNotification(withDetail(t.tunLinuxPermissionFailed || 'Failed to grant permission', err), 'error');
    }
}

// ---------------------------------------------------------------------------
// ⭐ 系统设置里的「订阅」子页(全局「订阅客户端伪装」下拉框 + 开关)已删除。
//   开关关掉与「自动」效果相同;伪装只在各订阅的编辑面板里设(默认「自动」:先用 Clash Verge,
//   被机场拒绝时自动换一家并记住)。以前全局选过的,启动时由后端迁到各订阅上。
// ---------------------------------------------------------------------------
//  initSettings -- main entry point
// ---------------------------------------------------------------------------
/**
 * 设置页的子页导航:左侧方块按钮切换显示哪一块面板(各块 `<details>` 被当成面板用:摘要用 CSS 藏起来,
 * 每块强制展开,由 JS 只显示当前那块)。
 *
 * ⭐ 它以前在 `initSettings()` 里接线,而 `main.js` 要先 `await initProxyToggle()` 等几步
 * 才调 `initSettings()`。macOS 上实测:「只有系统设置页卡死,其他都是好的;一般是启动时,有时过一阵
 * 好了」—— 侧边栏在那几步之前就接好了线,子页按钮却要等它们全部跑完(启动时恢复系统代理要先经 HTTP 取
 * 内核端口,最长 10 秒)。现在 `main.js` 在侧边栏接线之后、任何 `await` 之前就调它。
 * 只碰 DOM,幂等:重复调用不会重复绑定。
 */
export function initSettingsNav() {
    const settingsNav = document.getElementById('settings-nav');
    if (!settingsNav || settingsNav.dataset.navWired === '1') return;
    const settingsSections = Array.from(
        document.querySelectorAll('[data-page="settings"] .settings-section'),
    );
    if (settingsSections.length) {
        settingsNav.dataset.navWired = '1';
        /** @type {Map<string, HTMLElement>} */
        const panelByKey = new Map();
        for (const sec of settingsSections) {
            const key = sec
                .querySelector('.settings-summary [data-i18n]')
                ?.getAttribute('data-i18n');
            if (!key) continue;
            /** @type {HTMLDetailsElement} */ (sec).open = true;
            /** @type {HTMLElement} */ (sec).style.display = 'none';
            panelByKey.set(key, /** @type {HTMLElement} */ (sec));
        }
        const navButtons = Array.from(settingsNav.querySelectorAll('.settings-navbtn'));
        /** @type {string|null} */
        let activeKey = null;
        // 从别的页回到设置页时,当前子页也算「被显示」(面板里的状态可能早已过时)。
        document.querySelector('[data-nav="settings"]')?.addEventListener('click', () => {
            if (activeKey) Bus.emit(Events.SETTINGS_PANEL_SHOWN, activeKey);
        });
        // `role="tablist"` 下的按钮补上 tab 语义(读屏器与键盘用户能知道当前是哪一页)。
        for (const b of navButtons) b.setAttribute('role', 'tab');
        const activatePanel = (/** @type {string} */ key) => {
            for (const b of navButtons) {
                const active = /** @type {HTMLElement} */ (b).dataset.target === key;
                b.classList.toggle('active', active);
                b.setAttribute('aria-selected', String(active));
            }
            for (const [k, sec] of panelByKey) {
                sec.style.display = k === key ? '' : 'none';
            }
            activeKey = key;
            Bus.emit(Events.SETTINGS_PANEL_SHOWN, key);
        };
        // 「关于」: filled from the backend each time it opens (the core may have been
        // updated since), never at startup — `get_core_version` spawns the core.
        const about = initAboutPanel({
            protocolsEl: document.getElementById('about-protocols'),
            coreEl: document.getElementById('about-core'),
        });
        // 使用指南在子页显示时才画(侧栏图标、当前语言都在那一刻取)。
        initGuide(document.getElementById('settings-guide'));
        for (const b of navButtons) {
            b.addEventListener('click', () => {
                const target = /** @type {HTMLElement} */ (b).dataset.target;
                if (target) activatePanel(target);
                if (target === 'settingsAbout') void about.load();
            });
        }
        const firstKey = /** @type {HTMLElement} */ (navButtons[0])?.dataset.target;
        if (firstKey) activatePanel(firstKey);
    }
}

export async function initSettings() {
    // Portable builds keep every row: hiding one used to leave the dashboard's two control
    // columns visibly uneven. `isPortable` now only decides whether to self-heal the autostart
    // path below, because a portable folder is the case that can actually move.
    const isPortable = await invoke('get_portable_mode');

    const closeTrayToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-close-tray'));
    const lightweightModeToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-lightweight-mode'));
    const traySpeedToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-tray-speed'));
    const autostartToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-autostart'));
    const unifiedDelayToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-unified-delay'));
    const ipv6Toggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-ipv6'));
    const allowLanToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-allow-lan'));
    const updateGeoBtn = document.getElementById('update-geo-btn');
    const addTunnelBtn = document.getElementById('add-tunnel-btn');
    const tunnelsCount = document.getElementById('tunnels-count');
    const tunnelsList = document.getElementById('tunnels-list');
    const tunnelsEmpty = document.getElementById('tunnels-empty');
    /** @type {NodeListOf<HTMLElement>} */
    const themeCircles = document.querySelectorAll('[data-theme]');
    const checkUpdateBtn = /** @type {HTMLButtonElement|null} */ (document.getElementById('check-update-btn'));
    const nodeScrollToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-node-scroll'));
    const hideTimeoutToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-hide-timeout'));
    const latencyTimeoutInput = /** @type {HTMLInputElement|null} */ (document.getElementById('setting-latency-timeout'));
    const failoverToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-failover'));
    const skipCertToggle = /** @type {HTMLInputElement} */ (document.getElementById('setting-skip-cert'));
    /** @type {{ setValue: Function, getValue: Function }|null} */
    let utlsFpDropdown = null;
    const portConfigBtn = /** @type {HTMLButtonElement|null} */ (document.getElementById('port-config-btn'));
    const portDisplay = /** @type {HTMLElement|null} */ (document.getElementById('current-port-display'));
    const lockedPrefsBtn = /** @type {HTMLButtonElement|null} */ (document.getElementById('locked-prefs-btn'));
    const lockedPrefsCount = /** @type {HTMLElement|null} */ (document.getElementById('locked-prefs-count'));
    const coreUpdateStatusText = document.getElementById('core-update-status-text');
    const geoStatusText = document.getElementById('geo-status-text');
    const geoIpStatusText = document.getElementById('geoip-status-text');
    const configsList = document.getElementById('configs-list');
    const customArgsBtn = /** @type {HTMLButtonElement|null} */ (document.getElementById('custom-args-btn'));
    const customArgsCount = document.getElementById('custom-args-count');
    const showAdvancedToggle = /** @type {HTMLInputElement|null} */ (document.getElementById('setting-show-advanced'));
    const gotoAdvancedBtn = document.getElementById('btn-goto-advanced');
    const backSettingsBtn = document.getElementById('btn-back-settings');
    const opacitySlider = /** @type {HTMLInputElement} */ (document.getElementById('setting-opacity'));
    const opacityValText = document.getElementById('opacity-val-text');
    const restoreDefaultsBtn = document.getElementById('btn-restore-defaults');
    const openConfigFolderBtn = document.getElementById('open-config-folder-btn');
    const appMainContainer = document.getElementById('app-main-container');
    const themeModeContainer = document.getElementById('setting-theme-mode-container');
    const themeModeSlider = document.getElementById('setting-theme-mode-slider');
    /** @type {HTMLElement[]} */
    const themeModeButtons = Array.from(document.querySelectorAll('[data-theme-mode]'));

    // ---- Forward declarations (used before their full definition below) ----
    /** @type {any[]} */
    let currentTunnels = [];
    /** @type {string[]} */
    let currentCustomArgs = [];

    function updateCustomArgsCount() {
        if (customArgsCount) customArgsCount.textContent = String(currentCustomArgs.length);
    }

    // ---- Subscription & Config management (delegated to settings/subscriptions.js) ----
    // Initialized early so renderConfigs is available for language dropdown and drag-drop listeners.
    const subApi = initSubscriptionSettings({
        subAddBtn: document.getElementById('add-sub-btn'),
        importSubFileBtn: document.getElementById('import-sub-file-btn'),
        updateAllSubBtn: document.getElementById('update-all-sub-btn'),
        configsList,
        subCollapseAllBtn: document.getElementById('sub-collapse-all-btn'),
        subQrScanBtn: document.getElementById('sub-qr-scan-btn'),
    });

    // Node library (v2rayN-style) — standalone 节点 page
    initNodesPanel({
        nodesList: document.getElementById('nodes-list'),
        nodeImportBtn: document.getElementById('node-import-btn'),
        nodeClearBtn: document.getElementById('node-clear-btn'),
        nodeTestAllBtn: document.getElementById('node-test-all-btn'),
        nodeGroupAddBtn: document.getElementById('node-group-add-btn'),
        nodeCollapseAllBtn: document.getElementById('node-collapse-all-btn'),
        // 「节点组合」页的「组合订阅」子标签
        combosList: document.getElementById('combos-list'),
        comboAddBtn: document.getElementById('combo-add-btn'),
        comboTestAllBtn: document.getElementById('combo-test-all-btn'),
        comboCollapseAllBtn: document.getElementById('combo-collapse-all-btn'),
        tabGroupsBtn: document.getElementById('nodes-tab-groups'),
        tabCombosBtn: document.getElementById('nodes-tab-combos'),
        groupsToolbar: document.getElementById('nodes-groups-toolbar'),
        combosToolbar: document.getElementById('nodes-combos-toolbar'),
        // 「IP 优选」子标签
        ipoptList: document.getElementById('ipopt-nodes-list'),
        ipoptTestAllBtn: document.getElementById('ipopt-nodes-test-all-btn'),
        ipoptCollapseAllBtn: document.getElementById('ipopt-collapse-all-btn'),
        tabIpoptBtn: document.getElementById('nodes-tab-ipopt'),
        ipoptToolbar: document.getElementById('nodes-ipopt-toolbar'),
    });
    const renderConfigs = subApi.renderConfigs;

    // ---- Advanced settings navigation ----
    if (gotoAdvancedBtn) {
        gotoAdvancedBtn.onclick = () => {
            switchPage('advanced');
            // renderAdvancedSettings lives in ui.js (or its future module);
            // it is called via the navigation handler in initNavigation.
            // We import it lazily to avoid circular deps.
            import('./advanced.js').then(m => m.renderAdvancedSettings?.()).catch(() => {});
        };
    }

    // ---- Settings sub-page navigation ----
    // main.js 已在启动链最前面调过一次;这里再调是幂等的(单测 / 别的入口直接调 initSettings 时也有导航)。
    initSettingsNav();

    if (backSettingsBtn) {
        backSettingsBtn.onclick = () => {
            switchPage('settings');
        };
    }

    // ---- Custom args ----
    /** @param {string} value @returns {string[]} */
    function parseCustomArgs(value) {
        return value.split('\n').map((a) => a.trim()).filter((a) => a !== '');
    }


    async function openCustomArgsModal() {
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
        /** @type {any} */
        let settings;
        try {
            settings = await invoke(COMMANDS.GET_SETTINGS);
            currentCustomArgs = Array.isArray(settings.custom_args) ? settings.custom_args : [];
            updateCustomArgsCount();
        } catch (err) {
            settingsLogger.warn('Failed to load custom args settings', err);
            // 这是**读取**失败(以前报「保存失败」)
            showNotification(withDetail(t.loadFailed || 'Failed to load settings', err), 'error');
            return;
        }

        /** @type {HTMLTextAreaElement|null} */
        let textarea = null;
        /** @type {HTMLElement|null} */
        let errorEl = null;
        const setError = (/** @type {string} */ message) => {
            if (!errorEl) return;
            errorEl.textContent = message;
            errorEl.hidden = !message;
        };

        await dialog.open({
            title: t.customArgs || 'Custom Startup Arguments',
            trackChanges: true, // 有「保存」的表单 —— 改了之后点外面 / Esc 不关
            description: t.customArgsDesc || 'Extra CLI flags for Mihomo (one per line)',
            size: 'md',
            body: (bodyEl) => {
                bodyEl.classList.add('space-y-3');
                textarea = document.createElement('textarea');
                textarea.className = 'textarea-common h-28';
                // 以前的占位 `--ext-ui ui` 本身就被后端拒绝。`-m` = 用 geodata 模式(mihomo 允许的参数)。
                textarea.placeholder = '-m';
                textarea.value = currentCustomArgs.join('\n');
                textarea.addEventListener('input', () => setError(''));
                errorEl = document.createElement('div');
                errorEl.className = 'dialog-field-error';
                errorEl.setAttribute('aria-live', 'polite');
                errorEl.hidden = true;
                bodyEl.append(textarea, errorEl);
                textarea.focus();
            },
            actions: [
                { label: t.cancel || 'Cancel', variant: 'ghost', value: null },
                {
                    label: t.applyAndRestart || 'Apply & Restart Core',
                    variant: 'primary',
                    closeOnClick: false,
                    onClick: async (ctx, btn) => {
                        if (btn.disabled) return;
                        const customArgs = parseCustomArgs(textarea?.value || '');

                        ctx.setBusy(true);
                        btn.disabled = true;
                        const configPath = settings.last_config || 'config.yaml';
                        showNotification(t.notifSavingAndRestarting || 'Saving and restarting core...');
                        try {
                            // 后端在保存时就校验(唯一一份黑名单);被拒 ⇒ 错误显示在框里,不保存、不重启。
                            try {
                                await invoke(COMMANDS.PATCH_SETTINGS, { patch: { custom_args: customArgs } });
                            } catch (saveErr) {
                                setError(`${t.argsBlocked || 'Argument not allowed for security reasons'} — ${String(saveErr)}`);
                                textarea?.focus();
                                return;
                            }
                            invalidateSettingsCache();
                            currentCustomArgs = customArgs;
                            updateCustomArgsCount();
                            // `core_args_changed` 恒 L5(CLI 参数在进程生命周期内固定,
                            // 热重载**做不到**改它 —— 判据是「能不能做到」,不是「会不会断线」)。
                            await submitRuntimeIntent('core_args_changed', { configName: configPath, customArgs });
                            // TUN 经系统组件运行时,内核由系统组件以 root / SYSTEM 启动,不接收自定义参数 ——
                            //   以前照样说「内核已重启」。
                            if (getApiMode() === 'service' && customArgs.length > 0) {
                                showNotification(t.customArgsIgnoredInService || 'Saved. Custom startup arguments do not apply while the core runs through the system component.', 'warning');
                            } else {
                                showNotification(t.notifRestartSuccess || 'Core restarted successfully', 'success');
                            }
                            ctx.close(null);
                        } catch (err) {
                            const error = toError(err);
                            showNotification(withDetail(i18nT('customArgsApplyFailed'), error), 'error');
                        } finally {
                            ctx.setBusy(false);
                            btn.disabled = false;
                        }
                    },
                },
            ],
        });
    }

    customArgsBtn?.addEventListener('click', openCustomArgsModal);

    // ---- Language segmented toggle (2-segment sliding pill, same motif as run-mode) ----
    {
        const langSeg = document.getElementById('setting-lang-selector');
        const langSlider = document.getElementById('setting-lang-slider');
        const LANGS = ['en', 'zh'];
        /** @param {string} lang */
        const updateLangUI = (lang) => {
            const idx = LANGS.indexOf(lang);
            if (idx === -1) return;
            if (langSlider) langSlider.style.transform = `translateX(${idx * 100}%)`;
            langSeg?.querySelectorAll('[data-lang-value]').forEach((b, i) => {
                if (i === idx) {
                    b.classList.add('text-white');
                    b.classList.remove('text-[var(--text-secondary)]', 'hover:text-[var(--text-primary)]');
                } else {
                    b.classList.remove('text-white');
                    b.classList.add('text-[var(--text-secondary)]', 'hover:text-[var(--text-primary)]');
                }
            });
        };
        updateLangUI(appStore.get('currentLang'));
        langSeg?.querySelectorAll('[data-lang-value]').forEach(b => {
            b.addEventListener('click', () => {
                const value = /** @type {HTMLElement} */ (b).dataset.langValue;
                if (!value || value === appStore.get('currentLang')) return;
                setLanguage(value);
                appStore.set('currentLang', value);
                Bus.emit(Events.LANGUAGE_CHANGED, value);
                renderConfigs();
                updateLangUI(value);
            });
        });
    }

    // ---- Load current settings ----
    /** @type {any} */
    const settings = await invoke(COMMANDS.GET_SETTINGS);

    let advancedOptionsEnabled = !!settings.show_advanced_options;
    const syncAdvancedOptionsVisibility = () => {
        applyAdvancedOptionsVisibility(advancedOptionsEnabled, document, {
            tunEnabled: !!appStore.get('isTunEnabled'),
        });
    };
    if (showAdvancedToggle) showAdvancedToggle.checked = advancedOptionsEnabled;
    syncAdvancedOptionsVisibility();
    appStore.subscribe('isTunEnabled', syncAdvancedOptionsVisibility);
    showAdvancedToggle?.addEventListener('change', async () => {
        const enabled = showAdvancedToggle.checked;
        advancedOptionsEnabled = enabled;
        showAdvancedToggle.disabled = true;
        syncAdvancedOptionsVisibility();
        const result = await saveSetting('show_advanced_options', enabled);
        if (!result.ok) {
            showAdvancedToggle.checked = !enabled;
            advancedOptionsEnabled = !enabled;
            syncAdvancedOptionsVisibility();
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
            showNotification(t.saveFailed || 'Failed to save', 'error');
        }
        showAdvancedToggle.disabled = false;
    });

    // Sync global preferences to appStore immediately to prevent UI flicker
    // (these are loaded from settings.json before any async operations)
    if (settings.app_opacity != null) {
        const opacity = Number(settings.app_opacity);
        if (Number.isFinite(opacity)) {
            const clamped = Math.min(100, Math.max(0, opacity)) / 100;
            document.documentElement.style.setProperty('--app-opacity', String(clamped));
        }
    }

    if (closeTrayToggle) closeTrayToggle.checked = settings.close_to_tray;
    if (lightweightModeToggle) lightweightModeToggle.checked = settings.lightweight_mode || false;
    if (traySpeedToggle) traySpeedToggle.checked = settings.tray_speed_enabled || false;
    if (autostartToggle) {
        const autostartOn = await isAutoStartEnabled();
        autostartToggle.checked = autostartOn;
        // Self-heal: `enable()` records an ABSOLUTE path, so a portable folder that has been
        // moved since it was switched on still points at the old location. Re-registering is
        // idempotent and rewrites the entry to wherever this executable now lives.
        if (autostartOn && isPortable) {
            try {
                await enableAutoStart();
            } catch (err) {
                settingsLogger.warn('autostart path self-heal failed', err);
            }
        }
    }
    if (nodeScrollToggle) nodeScrollToggle.checked = !!settings.node_scroll;
    // Mirror node_scroll into appStore for synchronous reads by the dashboard
    // node/group lines (proxies.js setNodeLine · current-selection.js).
    appStore.set('nodeScroll', !!settings.node_scroll);
    if (hideTimeoutToggle) hideTimeoutToggle.checked = settings.hide_timeout_nodes || false;
    // 夹取后回填 —— settings.json 里若有越界值(手改过),界面要显示实际生效的那个。
    if (latencyTimeoutInput) latencyTimeoutInput.value = String(normalizeLatencyTimeout(settings.latency_timeout_ms));
    if (failoverToggle) failoverToggle.checked = settings.failover_enabled || false;
    if (skipCertToggle) skipCertToggle.checked = settings.default_skip_cert_verify || false;
    updateLockedPrefsCount(settings.locked_prefs);
    // Default uTLS fingerprint dropdown (NekoRay-style global TLS default).
    let persistedUtlsFp = settings.default_utls_fingerprint || '';
    utlsFpDropdown = initCustomDropdown({
        wrapId: 'utls-fp-wrap',
        triggerId: 'utls-fp-trigger',
        menuId: 'utls-fp-menu',
        labelId: 'utls-fp-label',
        selectId: 'utls-fp-select',
        /** @param {string} val */
        onChange: async (val) => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
            const result = await saveRuntimeIntent({ default_utls_fingerprint: val || null });
            // 以前保存失败时下拉框仍停在新值上,看起来像是改成功了。
            if (result.persisted) persistedUtlsFp = val;
            else utlsFpDropdown?.setValue(persistedUtlsFp);
            showNotification(
                result.ok ? (t.notifSettingsSaved || 'Settings saved') : result.persisted
                    ? (t.requireRestart || 'Saved, but not yet applied')
                    : (t.persistFailed || t.saveFailed || 'Failed to save'),
                result.ok ? 'success' : result.persisted ? 'warning' : 'error',
            );
        },
    }) || null;
    if (utlsFpDropdown) utlsFpDropdown.setValue(persistedUtlsFp);

    let persistedDnsEnhancedMode = settings.dns_enhanced_mode || '';
    /** @type {{ setValue: Function, getValue: Function }|null} */
    let dnsEnhancedModeDropdown = null;
    dnsEnhancedModeDropdown = initCustomDropdown({
        wrapId: 'dns-enhanced-mode-wrap',
        triggerId: 'dns-enhanced-mode-trigger',
        menuId: 'dns-enhanced-mode-menu',
        labelId: 'dns-enhanced-mode-label',
        selectId: 'dns-enhanced-mode-select',
        /** @param {string} val */
        onChange: async (val) => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
            const result = await saveRuntimeIntent({ dns_enhanced_mode: val || null });
            if (!result.persisted) {
                dnsEnhancedModeDropdown?.setValue(persistedDnsEnhancedMode);
                showNotification(t.saveFailed || 'Failed to save', 'error');
                return;
            }
            persistedDnsEnhancedMode = val;
            showNotification(
                result.ok ? (t.notifSettingsSaved || 'Settings saved') : (t.requireRestart || 'Saved, but not yet applied'),
                result.ok ? 'success' : 'warning',
            );
        },
    }) || null;
    dnsEnhancedModeDropdown?.setValue(persistedDnsEnhancedMode);
    // ⭐ DNS 兼容模式只在 DNS 改写或 TUN 开着时写进配置;两者都关时以前被静默忽略 —— 现在行内说明。
    const dnsModeInactiveHint = document.getElementById('dns-enhanced-mode-inactive');
    const dnsRewriteToggleEl = /** @type {HTMLInputElement|null} */ (document.getElementById('dns-rewrite-toggle'));
    const syncDnsModeHint = () => {
        const active = appStore.get('isTunEnabled') === true || dnsRewriteToggleEl?.checked === true;
        dnsModeInactiveHint?.classList.toggle('hidden', active);
    };
    syncDnsModeHint();
    appStore.subscribe('isTunEnabled', syncDnsModeHint);
    dnsRewriteToggleEl?.addEventListener('change', syncDnsModeHint);
    // DNS 改写开关由 dns-shared 异步回填(不触发 change)⇒ 打开面板 / 配置变化 / 恢复默认时也重算。
    Bus.on(Events.SETTINGS_PANEL_SHOWN, syncDnsModeHint);
    Bus.on(Events.CONFIG_UPDATED, syncDnsModeHint);
    Bus.on(Events.SETTINGS_RESTORED, syncDnsModeHint);

    let persistedSnifferEnabled = settings.sniffer_enabled == null ? '' : String(settings.sniffer_enabled);
    /** @type {{ setValue: Function, getValue: Function }|null} */
    let snifferEnabledDropdown = null;
    snifferEnabledDropdown = initCustomDropdown({
        wrapId: 'sniffer-enabled-wrap',
        triggerId: 'sniffer-enabled-trigger',
        menuId: 'sniffer-enabled-menu',
        labelId: 'sniffer-enabled-label',
        selectId: 'sniffer-enabled-select',
        /** @param {string} val */
        onChange: async (val) => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
            const parsed = val === '' ? null : val === 'true';
            const result = await saveRuntimeIntent({ sniffer_enabled: parsed });
            if (!result.persisted) {
                snifferEnabledDropdown?.setValue(persistedSnifferEnabled);
                showNotification(t.saveFailed || 'Failed to save', 'error');
                return;
            }
            persistedSnifferEnabled = val;
            showNotification(
                result.ok ? (t.notifSettingsSaved || 'Settings saved') : (t.requireRestart || 'Saved, but not yet applied'),
                result.ok ? 'success' : 'warning',
            );
        },
    }) || null;
    snifferEnabledDropdown?.setValue(persistedSnifferEnabled);

    let persistedTunStack = settings.tun_stack || '';
    /** @type {{ setValue: Function, getValue: Function }|null} */
    let tunStackDropdown = null;
    tunStackDropdown = initCustomDropdown({
        wrapId: 'tun-stack-wrap',
        triggerId: 'tun-stack-trigger',
        menuId: 'tun-stack-menu',
        labelId: 'tun-stack-label',
        selectId: 'tun-stack-select',
        /** @param {string} val */
        onChange: async (val) => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
            const result = await saveRuntimeIntent({ tun_stack: val || null });
            if (!result.persisted) {
                tunStackDropdown?.setValue(persistedTunStack);
                showNotification(t.saveFailed || 'Failed to save', 'error');
                return;
            }
            persistedTunStack = val;
            showNotification(
                result.ok ? (t.notifSettingsSaved || 'Settings saved') : (t.requireRestart || 'Saved, but not yet applied'),
                result.ok ? 'success' : 'warning',
            );
        },
    }) || null;
    tunStackDropdown?.setValue(persistedTunStack);

    // Core log-level — persist-only; effect on next core (re)start / config switch.
    let persistedCoreLogLevel = settings.log_level || '';
    /** @type {{ setValue: Function, getValue: Function }|null} */
    let coreLogLevelDropdown = null;
    coreLogLevelDropdown = initCustomDropdown({
        wrapId: 'core-log-level-wrap',
        triggerId: 'core-log-level-trigger',
        menuId: 'core-log-level-menu',
        labelId: 'core-log-level-label',
        selectId: 'core-log-level-select',
        /** @param {string} val */
        onChange: async (val) => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
            const result = await saveRuntimeIntent({ log_level: val || null });
            if (result.persisted) {
                persistedCoreLogLevel = val;
            } else {
                coreLogLevelDropdown?.setValue(persistedCoreLogLevel);
            }
            showNotification(
                result.ok ? (t.notifSettingsSaved || 'Settings saved') : result.persisted
                    ? (t.requireRestart || 'Saved, but not yet applied')
                    : (t.persistFailed || t.saveFailed || 'Failed to save'),
                result.ok ? 'success' : result.persisted ? 'warning' : 'error',
            );
        },
    }) || null;
    if (coreLogLevelDropdown) coreLogLevelDropdown.setValue(persistedCoreLogLevel);

    // Find-process-mode — persist-only; effect on next core (re)start / config switch.
    let persistedFindProcessMode = settings.find_process_mode || '';
    /** @type {{ setValue: Function, getValue: Function }|null} */
    let findProcessModeDropdown = null;
    findProcessModeDropdown = initCustomDropdown({
        wrapId: 'find-process-mode-wrap',
        triggerId: 'find-process-mode-trigger',
        menuId: 'find-process-mode-menu',
        labelId: 'find-process-mode-label',
        selectId: 'find-process-mode-select',
        /** @param {string} val */
        onChange: async (val) => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
            const result = await saveRuntimeIntent({ find_process_mode: val || null });
            if (result.persisted) {
                persistedFindProcessMode = val;
            } else {
                findProcessModeDropdown?.setValue(persistedFindProcessMode);
            }
            showNotification(
                result.ok ? (t.notifSettingsSaved || 'Settings saved') : result.persisted
                    ? (t.requireRestart || 'Saved, but not yet applied')
                    : (t.persistFailed || t.saveFailed || 'Failed to save'),
                result.ok ? 'success' : result.persisted ? 'warning' : 'error',
            );
        },
    }) || null;
    if (findProcessModeDropdown) findProcessModeDropdown.setValue(persistedFindProcessMode);
    appStore.set('failoverEnabled', settings.failover_enabled || false);
    appStore.set('networkOptimAutoApply', settings.network_optim_auto_apply ?? false);
    appStore.set('logAppEnabled', settings.log_app_enabled || false);
    appStore.set('logCoreEnabled', settings.log_core_enabled || false);
    appStore.set('logRetentionDays', settings.log_retention_days ?? 3);
    appStore.set('logMaxFileMb', settings.log_max_file_mb ?? 50);
    currentCustomArgs = Array.isArray(settings.custom_args) ? settings.custom_args : [];
    updateCustomArgsCount();

    // ---- Theme + Opacity (delegated to settings/theme.js) ----
    const _themeApi = initThemeSettings({
        savedThemeMode: settings.theme_mode || null,
        savedOpacity: settings.app_opacity != null ? settings.app_opacity : null,
        appMainContainer,
        themeCircles,
        opacitySlider,
        opacityValText,
        themeModeContainer,
        themeModeSlider,
        themeModeButtons,
        save: () => save(),
    });
    // 图片皮肤(在主题之后初始化:皮肤开启时会接管配色)
    const _skinApi = initSkinPage({ settings, themeApi: _themeApi });

    // ---- Restore defaults ----
    if (restoreDefaultsBtn) {
        restoreDefaultsBtn.onclick = async () => {
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
            const confirmed = await showConfirmModal(
                t.restoreDefaultsTitle || "Restore Defaults",
                t.restoreDefaultsConfirm || "Are you sure you want to restore all settings to default values?"
            );
            if (!confirmed) return;

            // 监听端口是进程级的,热重载改不了。端口意图确实会被清掉时走冷路径,
            // 否则「恢复默认」之后核还在旧端口上。读不到就按「会变」处理(冷路径保证生效)。
            /** @type {any} */
            const before = await invoke(COMMANDS.GET_SETTINGS).catch(() => null);
            const portsReset = !before
                || [before.mixed_port, before.socks_port, before.http_port].some((v) => v !== null && v !== undefined);

            // ⛔ 恢复默认接回:**先**落后端,成功后才改界面。这段流程自 1206dce 起
            // 不可达;以前的顺序是先把开关、主题、自启动全部改成默认值,再调后端 —— 后端一失败,
            // 界面就停在一套从没保存过的值上。
            try {
                await invoke(COMMANDS.RESTORE_DEFAULTS);
            } catch (err) {
                const error = toError(err);
                showNotification(withDetail(t.restoreFailed || 'Failed to restore defaults', error.message || err), 'error');
                return;
            }
            invalidateSettingsCache();

            // ⭐ 先读回后端恢复后的**真实值**,下面的开关一律按它回填。以前在前端再猜一遍默认值 ——
            //   Linux 上 `close_to_tray` 的默认是 false(5915d1e),这里却写死 true,下一次保存就把 true 写回去。
            //   读不到时才退回下面写的兜底值。
            /** @type {any} */
            const after = await invoke(COMMANDS.GET_SETTINGS).catch(() => null);
            /** @param {string} key @param {boolean} fallback @returns {boolean} */
            const restoredBool = (key, fallback) => (typeof after?.[key] === 'boolean' ? after[key] : fallback);

            /** @type {string[]} */
            const errors = [];
            /** @type {string[]} */
            const successItems = [];

            /**
             * @param {string} name
             * @param {() => Promise<void>} operation
             * @returns {Promise<boolean>}
             */
            const trackResult = async (name, operation) => {
                try {
                    await operation();
                    successItems.push(name);
                    return true;
                } catch (err) {
                    const error = toError(err);
                    settingsLogger.error(`Failed to reset ${name}`, err);
                    errors.push(`${name}: ${error.message || err}`);
                    return false;
                }
            };

            try {
                if (closeTrayToggle) {
                    closeTrayToggle.checked = restoredBool('close_to_tray', !isLinux());
                    settings.close_to_tray = closeTrayToggle.checked;
                }
                if (hideTimeoutToggle) {
                    hideTimeoutToggle.checked = restoredBool('hide_timeout_nodes', false);
                    settings.hide_timeout_nodes = hideTimeoutToggle.checked;
                    // Do NOT dispatch 'change' here: its handler fires a
                    // separate typed patch that is not awaited and races the
                    // backend restore transaction. hide_timeout_nodes=false is
                    // persisted by that transaction, and the handler's only other
                    // effect — Bus.emit(CONFIG_UPDATED) — is already emitted at the
                    // end of this restore flow.
                }
                if (nodeScrollToggle) {
                    nodeScrollToggle.checked = restoredBool('node_scroll', false);
                    settings.node_scroll = nodeScrollToggle.checked;
                    appStore.set('nodeScroll', nodeScrollToggle.checked);
                    successItems.push('nodeScroll');
                }
                if (failoverToggle) {
                    failoverToggle.checked = restoredBool('failover_enabled', false);
                    settings.failover_enabled = failoverToggle.checked;
                    appStore.set('failoverEnabled', failoverToggle.checked);
                }
                currentCustomArgs = Array.isArray(after?.custom_args) ? [...after.custom_args] : [];
                updateCustomArgsCount();
                settings.custom_args = [...currentCustomArgs];
                if (showAdvancedToggle) {
                    showAdvancedToggle.checked = restoredBool('show_advanced_options', false);
                    settings.show_advanced_options = showAdvancedToggle.checked;
                    advancedOptionsEnabled = showAdvancedToggle.checked;
                    syncAdvancedOptionsVisibility();
                }
                settings.log_level = null;
                settings.find_process_mode = null;
                persistedCoreLogLevel = '';
                persistedFindProcessMode = '';
                coreLogLevelDropdown?.setValue('');
                findProcessModeDropdown?.setValue('');

                if (autostartToggle) {
                    autostartToggle.checked = false;
                    await trackResult('autostart', async () => {
                        await disableAutoStart();
                    });
                }

                // 这三项是运行时偏好(恢复后为空 = 跟订阅走):下面 `loadSettingsFromCore()` 会按重建后的运行时回填,
                // 这里只是先摆一个占位值。
                if (unifiedDelayToggle) unifiedDelayToggle.checked = true;
                if (ipv6Toggle) ipv6Toggle.checked = false;
                if (allowLanToggle) allowLanToggle.checked = false;

                const dnsToggle = /** @type {HTMLInputElement} */ (document.getElementById('dns-rewrite-toggle'));
                if (dnsToggle) {
                    // `dns_rewrite_enabled` 为空 = 开(与 dns-shared.js 的读法一致)
                    dnsToggle.checked = restoredBool('dns_rewrite_enabled', true);
                    settings.dns_rewrite_enabled = dnsToggle.checked;
                }

                if (opacitySlider) {
                    const opacity = typeof after?.app_opacity === 'number' ? after.app_opacity : 100;
                    opacitySlider.value = String(opacity);
                    settings.app_opacity = opacity;
                    if (opacityValText) opacityValText.textContent = `${opacity}%`;
                    document.documentElement.style.setProperty('--app-opacity', String(opacity / 100));
                    if (appMainContainer) appMainContainer.style.backgroundColor = '';
                    successItems.push('opacity');
                }

                // Restore Defaults resets APP-scoped settings only. Tunnels and
                // Redir/TProxy ports are PROFILE-scoped (profile-preferences sidecar) — leave
                // them untouched. Writing `{tunnels: []}` here also created a spurious sidecar
                // entry that made RuntimeReadModel report redir/tproxy as "drifted" (M4). The
                // coordinator rebuild below still re-derives effective values from the raw profile.

                // 默认是暗色主题、不加载皮肤 —— 先关皮肤,下面的主题重置才会生效。
                settings.skin = null;
                await _skinApi.reset();
                successItems.push('skin');

                // Reset theme mode (default is dark; "auto" was removed)
                settings.theme_mode = 'dark';
                _themeApi.setThemeMode('dark', false);
                successItems.push('themeMode');

                // Reset global preference overrides (injected into runtime YAML)
                settings.mode = null;
                // `tun_enabled` / `sys_proxy_enabled` 不再被「恢复默认」清掉 —— 见后端
                // `apply_restored_defaults` 的注释。
                settings.mixed_port = null;
                settings.socks_port = null;
                settings.http_port = null;
                settings.ipv6 = null;
                settings.allow_lan = null;
                settings.unified_delay = null;
                settings.dns_nameservers = null;
                settings.dns_fallbacks = null;
                settings.dns_enhanced_mode = null;
                persistedDnsEnhancedMode = '';
                dnsEnhancedModeDropdown?.setValue('');
                settings.sniffer_enabled = null;
                persistedSnifferEnabled = '';
                snifferEnabledDropdown?.setValue('');
                settings.tun_stack = null;
                persistedTunStack = '';
                tunStackDropdown?.setValue('');

                // Accent is fixed to the single blue (theme-color picker removed).
                localStorage.removeItem('appTheme');
                applyTheme('blue');

                // ⭐ 后端现在整体回到全新安装的默认值(只保留订阅、节点选择、TUN / 系统代理状态等)。
                //   按它的真实值回填以前漏掉的控件,而不是在这里再猜一遍默认值(`after` 在上面读的)。
                if (after) {
                    if (skipCertToggle) skipCertToggle.checked = after.default_skip_cert_verify !== false;
                    if (lightweightModeToggle) lightweightModeToggle.checked = after.lightweight_mode === true;
                    if (traySpeedToggle) traySpeedToggle.checked = after.tray_speed_enabled === true;
                    syncLightweightState();
                    persistedUtlsFp = after.default_utls_fingerprint ?? '';
                    utlsFpDropdown?.setValue(persistedUtlsFp);
                    const timeout = adoptLatencyTimeoutMs(after.latency_timeout_ms);
                    if (latencyTimeoutInput) latencyTimeoutInput.value = String(timeout);
                    updateLockedPrefsCount(after.locked_prefs);
                    // 自动测速:后端已清掉 smart_auto_test,而调度还在跑 —— 一并停下。
                    if (autoTestToggle) autoTestToggle.checked = after.smart_auto_test === true;
                    setSmartAutoTestEnabled(after.smart_auto_test === true);
                    if (after.smart_auto_test !== true) stopSmartAutoTest();
                }
                await trackResult('shortcuts', resetShortcutsToDefaults);

                // The owned settings were already reset atomically in the backend (top of this
                // handler). Now make the runtime follow them.
                // 自定义启动参数被清掉时也要冷重启 —— 命令行参数热重载改不了,
                //   以前只发 `settings_changed`,运行中的内核仍带着旧参数。
                const argsReset = !before || (Array.isArray(before.custom_args) && before.custom_args.length > 0);
                await trackResult('runtime', async () => {
                    if (portsReset) {
                        await submitRuntimeIntent('ports_changed');   // 影响分级 L5
                    } else if (argsReset) {
                        await submitRuntimeIntent('core_args_changed', { configName: settings.last_config || 'config.yaml', customArgs: [] });
                    } else {
                        await submitRuntimeIntent('settings_changed');   // L2
                    }
                });
                // ⭐ 端口可能回到了默认值 —— 我们持有的系统代理要跟着改指向。
                await trackResult('systemProxy', async () => {
                    if ((await repointSystemProxyIfOwned()) === 'failed') {
                        throw new Error('could not re-point the system proxy');
                    }
                });
                invalidateSettingsCache();
                // Re-sync the core-preference toggles from the rebuilt runtime —
                // with null intents they now follow the profile's own values,
                // which may differ from the visual defaults preset above (F1).
                await loadSettingsFromCore();
                // ⭐ 运行时重建**之后**才通知自持状态的模块回填。以前在重建之前发 ——
                //   DNS 改写开关读的是旧内核的 `dns.enable`,恢复前是关的就一直显示关(设置与运行时其实都是开)。
                Bus.emit(Events.SETTINGS_RESTORED);

                // Re-render proxy list after settings are persisted (node_scroll CSS class depends on backend value)
                const proxyContainer = document.getElementById('proxies-list');
                if (proxyContainer) proxyContainer.innerHTML = '';
                // ⛔ **故意不传 changedFields** —— 「恢复默认设置」会把一整批设置写回默认值,
                // 其中若干项参与配置装配,代理面**可能**跟着变。判据在拿不到字段表时保守当作
                // 「变了」,这正是这里需要的方向:宁可多丢一次延迟,也不要留着一批描述旧配置的
                // 数字。
                Bus.emit(Events.CONFIG_UPDATED);

                if (errors.length === 0) {
                    showNotification(t.settingsRestored || t.restoreDefaultsDesc || "Settings restored to default", "success");
                } else {
                    showNotification(withDetail(t.partialRestore || 'Some settings failed to restore', errors.join(', ')), "warning");
                }
            } catch (err) {
                const error = toError(err);
                showNotification(withDetail(t.restoreFailed || 'Failed to restore defaults', error.message || err), 'error');
            }
        };
    }

    // Theme color/mode/circles are handled by initThemeSettings above

    // ---- Settings persistence ----
    // Returns {ok} so toggle handlers can revert + surface a failure instead of
    // silently reporting success/"restart to take effect" (Docs/客户端/29 · H1).
    /** @returns {Promise<{ ok: true } | { ok: false, error: unknown }>} */
    async function save() {
        try {
            /** @type {Record<string, any>} */
            const patch = {};
            if (closeTrayToggle) patch.close_to_tray = closeTrayToggle.checked;
            if (lightweightModeToggle) patch.lightweight_mode = lightweightModeToggle.checked;
            if (traySpeedToggle) patch.tray_speed_enabled = traySpeedToggle.checked;
            if (hideTimeoutToggle) patch.hide_timeout_nodes = hideTimeoutToggle.checked;
            if (failoverToggle) patch.failover_enabled = failoverToggle.checked;
            await invoke(COMMANDS.PATCH_SETTINGS, { patch });
            invalidateSettingsCache();
            return { ok: true };
        } catch (err) {
            settingsLogger.error('Failed to save settings', err);
            return { ok: false, error: err };
        }
    }

    /** Shared failure handler for the settings toggles: revert the checkbox +
     * surface an error toast so a failed persist never looks like success.
     * ⭐ 回到**保存前的值**,不再对当前值取反 —— 第二次点击落在第一次保存期间时,
     *   取反会回滚到错的一边。 */
    const revertToggleOnSaveFail = (/** @type {HTMLInputElement|null} */ toggle, /** @type {boolean} */ previous) => {
        if (toggle) toggle.checked = previous;
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
        showNotification(t.saveFailed || 'Failed to save', 'error');
    };

    const syncLightweightState = () => {
        if (lightweightModeToggle && closeTrayToggle) {
            lightweightModeToggle.disabled = !closeTrayToggle.checked;
            lightweightModeToggle.closest('.flex')?.classList.toggle('opacity-50', !closeTrayToggle.checked);
            if (!closeTrayToggle.checked && lightweightModeToggle.checked) {
                lightweightModeToggle.checked = false;
            }
        }
    };
    /**
     * ⭐ 开关在保存期间禁用(不再能在上一次保存还没落地时再拨一次),结束后按依赖关系重算可用性。
     * `run` 拿到的是**拨动之前**的值,失败时据此回滚。
     * @param {HTMLInputElement|null} toggle
     * @param {(previous: boolean) => Promise<void>} run
     */
    const whileSaving = (toggle, run) => async () => {
        if (!toggle) return;
        const previous = !toggle.checked;
        toggle.disabled = true;
        try {
            await run(previous);
        } finally {
            toggle.disabled = false;
            syncLightweightState();
        }
    };
    closeTrayToggle?.addEventListener('change', whileSaving(closeTrayToggle, async (previous) => {
        // 关掉「关闭到托盘」会连带关掉轻量模式 —— 失败时两个一起回到原样。
        const lightweightBefore = lightweightModeToggle?.checked ?? false;
        syncLightweightState();
        const r = await save();
        if (!r.ok) {
            revertToggleOnSaveFail(closeTrayToggle, previous);
            if (lightweightModeToggle) lightweightModeToggle.checked = lightweightBefore;
        }
    }));
    lightweightModeToggle?.addEventListener('change', whileSaving(lightweightModeToggle, async (previous) => {
        const r = await save();
        if (!r.ok) revertToggleOnSaveFail(lightweightModeToggle, previous);
    }));
    // ⛔ 这条监听第一版漏了,后果远大于它的体积:
    // `save()` 里有 `patch.tray_speed_enabled`,读回时也有 hydrate,唯独**没人监听 change**。
    // 原生 checkbox 拨了就变蓝,用户看到的是「开了」,而后端 `tray_speed_enabled` 永远是 false
    // ⇒ Rust 采集器从未启动 ⇒ Win 悬停无 tooltip、爪子不脉冲,整个功能看着像「没实现」。
    // 取证:真机 settings.json 里这一项是 false,而界面开关是开的。
    // 这一类(进了 patch 却没监听)由 `check:settings-toggles` 机器化守住。
    traySpeedToggle?.addEventListener('change', whileSaving(traySpeedToggle, async (previous) => {
        const r = await save();
        if (!r.ok) revertToggleOnSaveFail(traySpeedToggle, previous);
    }));

    // 「预览」。脉冲的启动条件是「窗口不可见 + 有流量」,所以只要界面开着
    // 就**一定**看不到它 —— 第一轮真机报「动画没有实现」,一半原因是压根没法把它调出来看。
    // 安静 UI:不弹 toast,按钮自己置灰 3 秒就是反馈,提示文案挂在 title 上。
    // ⭐ **mac / Linux 下线托盘速率读数,只留图标。**
    //
    // 那两端走的是 `set_title` —— **常驻**菜单栏的一行文字(不是 Windows 的悬停 tooltip),
    // 顶栏被 `DN 1.2M   UP 30K` 长期占着,观感不好。
    //
    // ⚠ 这一行由**开关 + 脉冲预览**两个控件组成,而它们在 mac/Linux 上**都**无效
    // (脉冲整块是 `#[cfg(windows)]`)⇒ 整行隐藏,而不是只藏按钮、留一个拨了没反应的开关。
    // 那是「有 UI 的空状态」,比本仓一直警惕的「没有 UI 的隐藏状态」更糟。
    // ⛔ 真正的闸在 Rust 侧 `traffic::set_enabled`(非 Windows 恒关)—— 只藏 UI 会让那串
    //    文字变成**关不掉的**。判据:`check:tray-traffic-labels`。
    const traySpeedRow = document.getElementById('tray-speed-row');
    if (traySpeedRow && !isWindows()) {
        traySpeedRow.style.display = 'none';
        // 连带上面那条分隔线,免得留一道悬空的横线。
        const divider = traySpeedRow.previousElementSibling;
        if (divider instanceof HTMLElement && divider.className.includes('h-px')) {
            divider.style.display = 'none';
        }
    }
    const trayPulsePreviewBtn = /** @type {HTMLButtonElement|null} */ (document.getElementById('tray-pulse-preview-btn'));
    if (trayPulsePreviewBtn) {
        // mac/Linux 走常驻文本、不做动画,那里这个按钮没有意义。
        if (!isWindows()) {
            trayPulsePreviewBtn.style.display = 'none';
        }
        trayPulsePreviewBtn.addEventListener('click', async () => {
            trayPulsePreviewBtn.disabled = true;
            try {
                await invoke(COMMANDS.PREVIEW_TRAY_PULSE);
            } catch (err) {
                settingsLogger.error('Tray pulse preview failed', err);
            }
            // 与 Rust 侧 PREVIEW_TICKS(3 秒)对齐;再多给 200ms 让最后一帧落地。
            setTimeout(() => { trayPulsePreviewBtn.disabled = false; }, 3200);
        });
    }
    syncLightweightState();
    // 用 change 而不是 input —— 边打字边存会把 "1"、"10"… 每个中间态都写一次盘
    // 并夹到下限,用户看着自己的输入被抢改。change 在失焦/回车时才触发。
    latencyTimeoutInput?.addEventListener('change', async () => {
        try {
            const applied = await setLatencyTimeoutMs(latencyTimeoutInput.value);
            latencyTimeoutInput.value = String(applied);   // 越界输入回显成实际生效值
        } catch (err) {
            // 保存失败要看得见(打包版没有 devtools),输入框回显成仍在生效的旧值。
            latencyTimeoutInput.value = String(getLatencyTimeoutMs());
            showNotification(withDetail(i18nT('saveFailed'), err), 'error');
        }
    });

    // 同上用 change。非法地址不是静默丢弃 —— 用户以为改成功了、之后所有节点都超时，
    // ⛔ 「测速地址」设置项已删除 —— 它在服务模式下不生效,是半个假开关。

    hideTimeoutToggle?.addEventListener('change', whileSaving(hideTimeoutToggle, async (previous) => {
        const r = await save();
        if (!r.ok) { revertToggleOnSaveFail(hideTimeoutToggle, previous); return; }
        // 「隐藏超时节点」只改列表的**展示过滤**(i18n:「在节点列表中隐藏不可用的节点」),
        // 代理面一个字段都没动 ⇒ 如实申报空集,别把用户刚测出来的延迟一起清掉。
        Bus.emit(Events.CONFIG_UPDATED, { changedFields: [] });
    }));
    failoverToggle?.addEventListener('change', whileSaving(failoverToggle, async (previous) => {
        appStore.set('failoverEnabled', failoverToggle.checked);
        const r = await save();
        if (!r.ok) {
            revertToggleOnSaveFail(failoverToggle, previous);
            appStore.set('failoverEnabled', previous);
        }
    }));
    autostartToggle?.addEventListener('change', whileSaving(autostartToggle, async (previous) => {
        try {
            if (autostartToggle.checked) {
                await enableAutoStart();
            } else {
                await disableAutoStart();
            }
        } catch (err) {
            const error = toError(err);
            autostartToggle.checked = previous;
            showNotification(withDetail(i18nT('autostartChangeFailed'), error), 'error');
        }
    }));

    // ---- Save config to core ----
    /**
     * @param {Record<string, any>} patch
     * @returns {Promise<boolean>}
     */
    async function saveConfigToCore(patch) {
        try {
            /** @type {any} */
            const result = await invoke(COMMANDS.UPDATE_CONFIG, { patch });
            await syncCoreConfig();

            // ⭐ `hot_reload_success` 现在是**观测值** ——
            // `false` 表示「应用了,但走的是冷重启」。配置**已经生效**,用户不需要做任何事,
            // 所以按「安静 UI」只记日志,不占通知位。
            //
            // ⚠ 这里原本弹的是 `requireRestart`(「请重启内核使其生效」)。那句话有两个问题:
            // ① 后端恒回 `true` ⇒ **这个分支是死代码**,从来没弹过;
            // ② 就算弹了也是错的 —— 冷重启已经由协调器做完了,没有什么需要用户去重启。
            if (result && !result.hot_reload_success) {
                settingsLogger.info('[saveConfigToCore] applied via a cold restart:', result.message);
            }
            return true;
        } catch (err) {
            settingsLogger.error('Failed to save config to core', err);
            /** @type {any} */
            const t2 = /** @type {any} */ (translations)[appStore.get('currentLang')];
            const error = toError(err);
            // 以前 `error.toString() || 回退` —— toString 永远非空,回退永远走不到。
            showNotification(withDetail(t2.failedSaveSettings || 'Failed to save settings to core', error), 'error');
            return false;
        }
    }

    /**
     * Persist formal settings as desired intent, then ask the coordinator to
     * assemble and apply one complete candidate. A failed apply keeps the
     * desired value so RuntimeReadModel can expose the drift for retry.
     * @param {Record<string, any>} patch
     * @returns {Promise<{ok: boolean, persisted: boolean, error?: unknown}>}
     */
    async function saveRuntimeIntent(patch) {
        const saved = await saveSettings(patch);
        if (!saved.ok) return { ok: false, persisted: false, error: saved.error };
        // 拨号偏好落盘即改变了探测核的测速环境 —— 导入节点页的旧结果作废(不等应用成败)。
        if ('default_skip_cert_verify' in patch || 'default_utls_fingerprint' in patch) {
            Bus.emit(Events.PROBE_ENV_CHANGED);
        }
        try {
            await submitRuntimeIntent('settings_changed');   // 影响分级 L2
            await syncCoreConfig();
            return { ok: true, persisted: true };
        } catch (error) {
            settingsLogger.warn('Runtime intent persisted but apply failed', error);
            return { ok: false, persisted: true, error };
        }
    }

    // ---- Core settings toggles ----
    unifiedDelayToggle?.addEventListener('change', whileSaving(unifiedDelayToggle, async (previous) => {
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
        const result = await saveRuntimeIntent({ unified_delay: unifiedDelayToggle.checked });
        if (!result.persisted) unifiedDelayToggle.checked = previous;
        showNotification(
            result.ok ? (t.saveSuccess || 'Saved') : result.persisted
                ? (t.requireRestart || 'Saved, but not yet applied')
                : (t.persistFailed || t.saveFailed || 'Failed to save'),
            result.ok ? 'success' : result.persisted ? 'warning' : 'error',
        );
    }));

    ipv6Toggle?.addEventListener('change', whileSaving(ipv6Toggle, async (previous) => {
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
        const result = await saveRuntimeIntent({ ipv6: ipv6Toggle.checked });
        if (!result.persisted) ipv6Toggle.checked = previous;
        showNotification(
            result.ok ? (t.saveSuccess || 'Saved') : result.persisted
                ? (t.requireRestart || 'Saved, but not yet applied')
                : (t.persistFailed || t.saveFailed || 'Failed to save'),
            result.ok ? 'success' : result.persisted ? 'warning' : 'error',
        );
    }));

    skipCertToggle?.addEventListener('change', whileSaving(skipCertToggle, async (previous) => {
        // Injection happens in prepare_runtime_config, and a coordinator
        // rebuild re-derives from the raw profile — so this can apply immediately
        // (and toggling OFF also removes previously injected flags). No restart.
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
        const result = await saveRuntimeIntent({ default_skip_cert_verify: skipCertToggle.checked });
        if (!result.persisted) skipCertToggle.checked = previous;
        showNotification(
            result.ok ? (t.saveSuccess || 'Saved') : result.persisted
                ? (t.requireRestart || 'Saved, but not yet applied')
                : (t.persistFailed || t.saveFailed || 'Failed to save'),
            result.ok ? 'success' : result.persisted ? 'warning' : 'error',
        );
    }));

    allowLanToggle?.addEventListener('change', whileSaving(allowLanToggle, async (previous) => {
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
        const result = await saveRuntimeIntent({ allow_lan: allowLanToggle.checked });
        if (!result.persisted) allowLanToggle.checked = previous;
        showNotification(
            result.ok ? (t.saveSuccess || 'Saved') : result.persisted
                ? (t.requireRestart || 'Saved, but not yet applied')
                : (t.persistFailed || t.saveFailed || 'Failed to save'),
            result.ok ? 'success' : result.persisted ? 'warning' : 'error',
        );
    }));

    // ---- Port configuration modal (dialog.* 统一浮层) ----
    /**
     * Validate a port value: must be a decimal integer in [0, 65535] or empty (0 = disabled).
     * Rejects hex (0x10), octal, scientific notation, and decimals.
     * @param {string} raw
     * @returns {number} Parsed port (0 for empty = disable), or NaN if invalid.
     */
    function parsePortValue(raw) {
        const trimmed = raw.trim();
        if (trimmed === '') return 0; // empty = disable (0)
        if (!/^\d+$/.test(trimmed)) return NaN; // reject non-decimal-integer strings
        return Number(trimmed);
    }

    /**
     * Open the port config dialog (S10 · 07 §14.6): values come from settings.json only
     * (the control plane owns them); save writes settings.json and applies through the
     * standard REBUILD_AND_APPLY pipeline. redir/tproxy are app-removed keys — no entry.
     */
    async function openPortModal() {
        /** @type {any} */ let userSettings;
        try {
            userSettings = await invoke(COMMANDS.GET_SETTINGS);
        } catch (err) {
            settingsLogger.warn('Failed to load port config for modal', err);
            // 无输入框可内联 → 入应用日志 + 导航红点(F5:原来只 console.warn,点按钮零反馈)。
            const tt = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
            showNotification(tt.portConfigLoadFailed || 'Failed to load port configuration', 'error');
            return;
        }

        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
        // S10(发布收口-07 §14.6)：受管端口只回显 Settings —— 不再 `?? core[...]` 回退，
        // settings.json 就是权威；运行配置里的值本就由它经 enforce_control_plane 落地。
        // redir/tproxy 属应用不提供的功能(§5.10-A 删除组)，入口已下线。
        // ⭐ 显示生效值、全部预设 —— 没设过就是应用默认(混合 7890、SOCKS5 7891)。
        const { mixed: mixedInit, socks: socksInit } = portDialogInitialValues(userSettings);

        /** @type {HTMLInputElement|null} */ let mixedInput = null;
        /** @type {HTMLInputElement|null} */ let socksInput = null;
        /** @type {HTMLElement|null} 校验错误内联行(.dialog-field-error) */ let portErrorEl = null;
        const setPortError = (/** @type {string} */ message) => {
            if (!portErrorEl) return;
            portErrorEl.textContent = message;
            portErrorEl.hidden = !message;
        };

        /** 构造单个端口字段(标签 + number 输入 + 提示)。 */
        const mkField = (/** @type {string} */ labelText, /** @type {string} */ placeholder, /** @type {string} */ hintText, /** @type {string} */ value) => {
            const wrap = document.createElement('div');
            const label = document.createElement('label');
            label.className = 'block text-2xs text-[var(--text-muted)] mb-2';
            label.textContent = labelText;
            const input = document.createElement('input');
            input.type = 'number';
            input.min = '0';
            input.max = '65535';
            input.className = 'input-common placeholder:text-[var(--text-tertiary)] w-full';
            input.placeholder = placeholder;
            input.value = value;
            const hint = document.createElement('p');
            hint.className = 'text-2xs text-[var(--text-muted)] mt-1.5 ml-1';
            hint.textContent = hintText;
            wrap.append(label, input, hint);
            return { wrap, input };
        };

        dialog.open({
            title: t.portConfigTitle || 'Port Configuration',
            description: t.portConfigDesc || 'Set ports for proxy protocols',
            size: 'md',
            trackChanges: true, // 有「保存」的表单 —— 改了之后点外面 / Esc 不关
            showClose: true,
            body: (bodyEl) => {
                bodyEl.classList.add('space-y-4');
                const m = mkField(t.mixedPort || 'Mixed Port', '7890', t.mixedPortHint || 'HTTP & SOCKS5 combined port (0 to disable)', mixedInit);
                const s = mkField(t.socksPort || 'SOCKS5 Port', t.socksPortPlaceholder || '未启用（填端口号即开启）', t.socksPortHint || 'Standalone SOCKS5 proxy port (0 to disable)', socksInit);
                mixedInput = m.input; socksInput = s.input;
                bodyEl.append(m.wrap, s.wrap);
                portErrorEl = document.createElement('div');
                portErrorEl.className = 'dialog-field-error';
                portErrorEl.setAttribute('aria-live', 'polite');
                portErrorEl.hidden = true;
                bodyEl.appendChild(portErrorEl);
                // 输入即清错误
                [mixedInput, socksInput].forEach((el) => el?.addEventListener('input', () => setPortError('')));
            },
            actions: [
                { label: t.cancel || 'Cancel', variant: 'ghost', value: null },
                {
                    label: t.confirm || 'Confirm',
                    variant: 'primary',
                    closeOnClick: false,
                    onClick: async (ctx, btn) => {
                        const mixedVal = parsePortValue(mixedInput?.value || '');
                        const socksVal = parsePortValue(socksInput?.value || '');

                        const ports = [
                            { val: mixedVal, settingsKey: 'mixed_port', input: mixedInput },
                            { val: socksVal, settingsKey: 'socks_port', input: socksInput },
                        ];
                        // 校验(内联 .dialog-field-error,聚焦问题字段,保持弹窗打开)。
                        // Validate range (0 = disabled, 1-65535 = valid port)
                        for (const { val, input } of ports) {
                            if (!Number.isInteger(val) || val < 0 || val > 65535) {
                                setPortError(t.portRangeError || 'Port must be between 0 and 65535');
                                input?.focus();
                                return; // 保持打开
                            }
                        }
                        // Require at least one active proxy port (mixed or socks)
                        if (mixedVal === 0 && socksVal === 0) {
                            setPortError(t.portAllDisabledError || 'At least one proxy port (Mixed or SOCKS5) must be enabled');
                            mixedInput?.focus();
                            return;
                        }
                        // Check for duplicates (0 = disabled, ignored)
                        const activePorts = ports.filter(pp => pp.val > 0).map(pp => pp.val);
                        if (new Set(activePorts).size !== activePorts.length) {
                            setPortError(t.portDuplicateError || 'Ports must not duplicate each other');
                            return;
                        }
                        setPortError('');
                        // S10(§14.6)：受管端口只写 settings.json，然后经标准装配管线
                        // REBUILD_AND_APPLY 落地 —— 不再直接 PATCH 运行配置。
                        // redir/tproxy 属删除组，enforcer 会无条件剥离，无需入口。
                        /** @type {Record<string, number>} */
                        const settingsPatch = { http_port: 0 };
                        for (const { val, settingsKey } of ports) {
                            settingsPatch[settingsKey] = val;
                        }

                        ctx.setBusy(true);
                        btn.disabled = true;
                        try {
                            const saved = await saveSettings(settingsPatch);
                            if (!saved.ok) {
                                showNotification(t.persistFailed || 'Failed to save', 'error');
                                return;
                            }
                            // ⭐ **L5**:监听端口是进程级的 —— 热重载改不了它。
                            // 上一版走 REBUILD_AND_APPLY(热),端口设置**很可能根本没生效**。
                            await submitRuntimeIntent('ports_changed');
                            // ⭐ 我们持有的系统代理还指着旧端口 —— 不改指向就是全机断网。
                            await repointSystemProxyIfOwned();
                            await loadSettingsFromCore();
                            ctx.close(true);
                        } catch (err) {
                            settingsLogger.warn('Failed to apply port configuration', err);
                            showNotification(t.saveFailed || 'Failed to save', 'error');
                        } finally {
                            ctx.setBusy(false);
                            btn.disabled = false;
                        }
                    },
                },
            ],
        });
    }

    if (portConfigBtn) {
        portConfigBtn.addEventListener('click', openPortModal);
    }

    // ---- Locked keys (T4 protected layer) ----
    // Keys the user marks UI-owned; the backend re-asserts them onto run_config
    // after overrides run so a Prism/JS override cannot clobber them. This list
    // MUST match `core_process::LOCKABLE_PREF_KEYS` exactly.
    const LOCKABLE_PREFS = [
        { key: 'mode', i18n: 'mode' },
        { key: 'tun', i18n: 'tunMode' },
        { key: 'mixed-port', i18n: 'mixedPort' },
        { key: 'socks-port', i18n: 'socksPort' },
        { key: 'port', i18n: 'httpPort' },
        { key: 'ipv6', i18n: 'ipv6Support' },
        { key: 'allow-lan', i18n: 'allowLan' },
        { key: 'unified-delay', i18n: 'unifiedDelay' },
        // ⭐ uTLS 指纹已移出「可锁定偏好」—— 它不再是单个顶层值,
        // 而是逐 proxy 的加法(与 `skip-cert-verify` 同形,后者本来就不在这张表里)。
    ];

    /** @param {any} list */
    function updateLockedPrefsCount(list) {
        if (lockedPrefsCount) lockedPrefsCount.textContent = String(Array.isArray(list) ? list.length : 0);
    }

    async function openLockedPrefsModal() {
        /** @type {any} */
        let currentSettings;
        try {
            currentSettings = await invoke(COMMANDS.GET_SETTINGS);
        } catch (err) {
            settingsLogger.warn('Failed to load settings for locked-prefs modal', err);
            // 无输入框可内联 → 入应用日志 + 导航红点(F5)。
            const tt = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
            showNotification(tt.lockedPrefsLoadFailed || 'Failed to load settings', 'error');
            return;
        }
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
        const locked = new Set(Array.isArray(currentSettings.locked_prefs) ? currentSettings.locked_prefs : []);
        /** @type {HTMLInputElement[]} */
        const inputs = [];

        dialog.open({
            title: t.lockedKeys || 'Locked Keys',
            trackChanges: true, // 有「保存」的表单 —— 改了之后点外面 / Esc 不关
            description: t.lockedKeysDialogDesc || 'Locked settings stay authoritative — Prism/JS overrides cannot change them.',
            size: 'md',
            showClose: true,
            body: (/** @type {HTMLElement} */ bodyEl) => {
                bodyEl.classList.add('divide-y', 'divide-[var(--jiojiopaw-bg-muted)]');
                for (const { key, i18n } of LOCKABLE_PREFS) {
                    const row = document.createElement('div');
                    row.className = 'flex items-center justify-between py-2.5';
                    const label = document.createElement('span');
                    label.className = 'text-sm text-[var(--text-secondary)]';
                    label.textContent = t[i18n] || key;
                    const code = document.createElement('span');
                    code.className = 'text-2xs text-[var(--text-tertiary)] ml-2';
                    code.textContent = key;
                    label.appendChild(code);
                    const wrap = document.createElement('label');
                    wrap.className = 'ios-switch';
                    const input = document.createElement('input');
                    input.type = 'checkbox';
                    input.checked = locked.has(key);
                    input.dataset.prefKey = key;
                    const slider = document.createElement('span');
                    slider.className = 'switch-slider';
                    wrap.append(input, slider);
                    row.append(label, wrap);
                    bodyEl.append(row);
                    inputs.push(input);
                }
            },
            actions: [
                { label: t.cancel || 'Cancel', variant: 'ghost', value: null },
                {
                    label: t.confirm || 'Confirm',
                    variant: 'primary',
                    closeOnClick: false,
                    onClick: async (/** @type {any} */ ctx, /** @type {HTMLButtonElement} */ btn) => {
                        const chosen = inputs.filter((i) => i.checked).map((i) => i.dataset.prefKey);
                        ctx.setBusy(true);
                        btn.disabled = true;
                        try {
                            await invoke(COMMANDS.PATCH_SETTINGS, { patch: { locked_prefs: chosen } });
                            await submitRuntimeIntent('settings_changed');   // 影响分级 L2
                            updateLockedPrefsCount(chosen);
                            showNotification(t.saved || 'Saved', 'success');
                            ctx.close();
                        } catch (err) {
                            settingsLogger.warn('Failed to save locked_prefs', err);
                            showNotification(t.saveFailed || 'Failed to save', 'error');
                        } finally {
                            ctx.setBusy(false);
                            btn.disabled = false;
                        }
                    },
                },
            ],
        });
    }

    if (lockedPrefsBtn) {
        lockedPrefsBtn.addEventListener('click', openLockedPrefsModal);
    }

    // ---- Geo data update ----
    // ⭐ 其它网络操作(模式切换、TUN、订阅切换……)进行中时 Geo 按钮点了不会执行 ——
    //   以前没有任何迹象。现在按钮本身变灰并挂说明(安静 UI 下 info 级通知只进日志,当下看不见)。
    if (updateGeoBtn) markBusyWhileNetworkUpdating(updateGeoBtn);
    updateGeoBtn?.addEventListener('click', async () => {
        // 同上,进行中给出提示而不是静默返回。
        if (appStore.get('isNetworkUpdating')) {
            showNotification(getStatusTexts().notifNetworkBusy || 'Another network operation is in progress — try again when it finishes.', 'info');
            return;
        }
        appStore.set('isNetworkUpdating', true);

        const spinner = document.getElementById('geo-spinner');
        spinner?.classList.remove('hidden');
        updateGeoBtn.classList.add('opacity-50', 'pointer-events-none');

        try {
            // 取翻译挪进 try 并带回退 —— 以前它在 try 外,语言值无效时在这里抛错,`finally` 不执行,
            // 全局互斥 `isNetworkUpdating` 永远卡在 true(模式切换、TUN、订阅切换都跟着静默无响应)。
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
            showNotification(t.notifGeoUpdating || "Updating the rule library...");
            const outcome = /** @type {any} */ (await invoke(COMMANDS.UPDATE_GEO_DATA));
            // ⭐ / D-7:只下载、不重启内核 —— 重启内核后生效;要马上生效点「立即生效」。
            // ⭐ 两个文件都与上游一致 ⇒ 什么都没换,说「已是最新」,不出现「立即生效」。
            showNotification(i18nT(outcome?.changed === false ? 'notifGeoUpToDate' : 'notifGeoDownloaded'), 'success');
            await refreshGeoStatus();
        } catch (err) {
            const error = toError(err);
            showNotification(withDetail(i18nT('geoUpdateFailed'), error), 'error');
        } finally {
            appStore.set('isNetworkUpdating', false);
            spinner?.classList.add('hidden');
            updateGeoBtn.classList.remove('opacity-50', 'pointer-events-none');
        }
    });

    // ⭐ 「立即生效」:重启内核,让已下载的规则数据生效(内核只在启动时读它们)。
    const applyGeoBtn = document.getElementById('apply-geo-btn');
    if (applyGeoBtn) markBusyWhileNetworkUpdating(applyGeoBtn);
    applyGeoBtn?.addEventListener('click', async () => {
        if (appStore.get('isNetworkUpdating')) {
            showNotification(getStatusTexts().notifNetworkBusy || 'Another network operation is in progress — try again when it finishes.', 'info');
            return;
        }
        appStore.set('isNetworkUpdating', true);
        try {

            // ⛔ Geo 免重启这一项**未交付,能力门没过**,「立即生效」仍是固定冷重启。
            //
            // 已核到的:随包内核是 **Mihomo Meta v1.19.29**,二进制里**存在** `updateGeoDatabases`
            // 处理器符号 ⇒ 功能编译进去了。
            // 没核到的:① 它挂在哪个路由、什么 HTTP 方法(Go 的 chi 路由把路径拆成片段注册,
            // `/configs/geo` 不以完整字面量出现在二进制里,strings 搜不到);② 更关键的 ——
            // **调用之后是否真的免重启生效**。后者只有跑起来的核能回答。
            //
            // §12 明确不批准「未验证随包 Mihomo 能力就直接取消 Geo 重启」,所以这里**故意不改**。
            // 猜一个 HTTP 方法写进生产代码,失败时的表现是「更新完悄悄没生效」—— 比现在多一次
            // 重启糟得多。
            //
            // 真机会话把门跑完即可结论:核运行时对 `/configs/geo` 分别试 POST 与 PUT,再比对
            // 更新前后 `geosite`/`geoip` 的规则命中是否变化、且 `get_core_pid()` 不变。
            /** @type {any} */
            // `geo_updated` 恒 L4(核只在启动时读 geo 数据,`PUT /configs` 换不了它)。
            // 文件已经下好,失败的只是重启 —— 别说成「Geo 数据库更新失败」。
            try {
                await submitRuntimeIntent('geo_updated');
            } catch (restartErr) {
                showNotification(withDetail(i18nT('geoUpdatedRestartFailed'), restartErr), 'error');
                return;
            }
            // 「已生效并重启内核」放在重启**之后**说(以前在重启前就报成功)。
            showNotification(i18nT('notifGeoUpdateSuccess'), 'success');
        } finally {
            appStore.set('isNetworkUpdating', false);
            await refreshGeoStatus();
        }
    });

    // ⭐ / D-7 · 自动更新开关 + 间隔(默认开、每天);后台任务按它下载,不重启内核。
    const geoAutoToggle = /** @type {HTMLInputElement|null} */ (document.getElementById('setting-geo-auto-update'));
    let persistedGeoAuto = settings.geo_auto_update !== false;
    let persistedGeoInterval = String(settings.geo_update_interval_hours || 24);
    if (geoAutoToggle) geoAutoToggle.checked = persistedGeoAuto;
    /** @param {Record<string, any>} patch @param {() => void} revert */
    const saveGeoSetting = async (patch, revert) => {
        try {
            await invoke(COMMANDS.PATCH_SETTINGS, { patch });
            invalidateSettingsCache();
            return true;
        } catch (err) {
            revert();
            showNotification(withDetail(i18nT('saveFailed'), err), 'error');
            return false;
        }
    };
    geoAutoToggle?.addEventListener('change', async () => {
        const next = geoAutoToggle.checked;
        if (await saveGeoSetting({ geo_auto_update: next }, () => { geoAutoToggle.checked = persistedGeoAuto; })) {
            persistedGeoAuto = next;
        }
    });
    /** @type {{ setValue: Function, getValue: Function }|null|undefined} */
    let geoIntervalDropdown = null;
    geoIntervalDropdown = initCustomDropdown({
        wrapId: 'geo-interval-wrap',
        triggerId: 'geo-interval-trigger',
        menuId: 'geo-interval-menu',
        labelId: 'geo-interval-label',
        selectId: 'geo-interval-select',
        /** @param {string} val */
        onChange: async (val) => {
            const hours = Number(val) || 24;
            if (await saveGeoSetting({ geo_update_interval_hours: hours }, () => geoIntervalDropdown?.setValue(persistedGeoInterval))) {
                persistedGeoInterval = String(hours);
            }
        },
    });
    geoIntervalDropdown?.setValue(persistedGeoInterval);
    // 后台自动更新完成 ⇒ 刷新状态(出现「已下载,下次启动生效」与「立即生效」)。
    void listen('geo-data-updated', () => { void refreshGeoStatus(); });

    // ---- Tunnel management (delegated to settings/tunnels.js) ----
    const tunnelApi = initTunnelSettings({
        addTunnelBtn,
        tunnelsCount,
        tunnelsList,
        tunnelsEmpty,
        initialTunnels: currentTunnels,
        saveConfigToCore,
    });

    // ---- Load settings from core ----
    // Reads user preferences from settings.json; falls back to core config
    // for any field that is null (meaning "use YAML default").
    const loadSettingsFromCore = async () => {
        try {
            const [userSettings, coreConfig] = await Promise.all([
                invoke(COMMANDS.GET_SETTINGS),
                invoke(COMMANDS.READ_CONFIG).catch(() => ({})),
            ]);
            /** @type {any} */
            const config = coreConfig || {};
            // Base (fallback) values from settings.json → core config; the coordinator's
            // EFFECTIVE value + drift markers are overlaid by applyRuntimeDrift() (below, and
            // reactively on every runtime-read-model-updated event).
            if (unifiedDelayToggle) unifiedDelayToggle.checked = userSettings.unified_delay != null ? !!userSettings.unified_delay : config['unified-delay'] !== false;
            if (ipv6Toggle) ipv6Toggle.checked = userSettings.ipv6 != null ? !!userSettings.ipv6 : !!config.ipv6;
            if (allowLanToggle) allowLanToggle.checked = userSettings.allow_lan != null ? !!userSettings.allow_lan : !!config['allow-lan'];

            // Update port display — use settings.json values when set, fallback to core config
            if (portDisplay) {
                // F8: only HTTP-capable ports (mixed / http). The SOCKS port isn't usable as the
                // system-proxy port, so it must not appear in this badge.
                const settingsPort = [userSettings.mixed_port, userSettings.http_port]
                    .find((port) => port != null && port > 0);
                const displayPort = settingsPort
                    || config['mixed-port'] || config.port || 0;
                portDisplay.textContent = displayPort > 0 ? String(displayPort) : '--';
            }

            if (config.tunnels && Array.isArray(config.tunnels)) {
                currentTunnels = config.tunnels;
            } else {
                currentTunnels = [];
            }
            tunnelApi.setTunnels(currentTunnels);

            // Overlay coordinator effective value + drift markers.
            applyRuntimeDrift();
        } catch (err) {
            settingsLogger.error('Failed to load core config into settings', err);
        }
    };

    // ---- Open config folder ----
    openConfigFolderBtn?.addEventListener('click', async () => {
        try {
            await openConfigFolder();
        } catch (err) {
            const error = toError(err);
            showNotification(withDetail(i18nT('openFolderFailed'), error), 'error');
        }
    });

    // ---- Drag-and-drop import listener ----
    if (_dropUnlisten) {
        _dropUnlisten();
    }
    if (typeof listen === 'function') {
        listen('profiles-imported', (/** @type {{ payload: number }} */ event) => {
            const importedCount = event.payload;
            if (importedCount > 0) {
                /** @type {any} */
                const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
                showNotification(`${t.profilesImported?.replace('{count}', importedCount) || `Successfully imported ${importedCount} profile(s)`}`, 'success');
                if (typeof /** @type {any} */ (window).refreshConfigs === 'function') {
                    /** @type {any} */ (window).refreshConfigs();
                }
                renderConfigs();
            }
        }).then(unlisten => {
            _dropUnlisten = unlisten;
        }).catch(e => settingsLogger.warn('Failed to listen for profiles-imported event', e));
    }

    // Theme circles are handled by initThemeSettings above

    // ---- Node scroll toggle ----
    nodeScrollToggle?.addEventListener('change', whileSaving(nodeScrollToggle, async (previous) => {
        const enabled = nodeScrollToggle.checked;
        // Persist first; on failure revert the toggle + notify (unified helper) and apply nothing —
        // consistent with sibling toggles instead of swallowing the error (#3).
        const r = await saveSetting('node_scroll', enabled);
        if (!r.ok) { revertToggleOnSaveFail(nodeScrollToggle, previous); return; }
        // The marquee reads this at hover time, so the toggle is live immediately.
        // This used to clear #proxies-list and emit CONFIG_UPDATED to force a full rebuild,
        // because the scroll state was baked into the markup at render time.
        appStore.set('nodeScroll', enabled);
    }));

    // ---- Core / Geo update status ----
    let currentCoreVersion = "";
    /** @type {{ version?: string, download_url?: string, published_at?: string|null }|null} */
    let latestCoreUpdateInfo = null;
    let coreHasUpdate = false;
    /**
     * 内核行最近一次的状态输入。「立即更新」结束时按它恢复按钮 —— 以前 `finally` 一律
     * `disabled = false`,而 `opacity-40` 还挂着:看似灰掉、其实能点。
     * @type {import('./update-action-state.js').UpdateRowInput}
     */
    let lastCoreRow = { checking: true };
    /** @param {import('./update-action-state.js').UpdateRowInput} input */
    const applyCoreRow = (input) => {
        lastCoreRow = input;
        applyUpdateRow('core-update-dot', checkUpdateBtn, input);
    };

    /** @returns {Record<string, any>} */
    const getStatusTexts = () => /** @type {any} */ (translations)[appStore.get('currentLang')] || {};

    /** @param {unknown} value */
    const formatVersionLabel = (value) => {
        const text = String(value || '').trim();
        if (!text) return getStatusTexts().unknown || 'Unknown';
        return text.startsWith('v') || text.startsWith('V') ? text : `v${text}`;
    };

    /** @param {unknown} value */
    const formatStatusDate = (value) => {
        const texts = getStatusTexts();
        if (value == null || value === '') return texts.unknown || 'Unknown';
        const timestamp = typeof value === 'number' ? value * 1000 : Date.parse(String(value));
        if (!Number.isFinite(timestamp)) return texts.unknown || 'Unknown';
        return new Intl.DateTimeFormat(appStore.get('currentLang') || undefined, {
            year: 'numeric', month: 'numeric', day: 'numeric',
        }).format(timestamp);
    };

    /** @param {boolean} hasUpdate @param {boolean} [failed] */
    const formatUpdateState = (hasUpdate, failed = false) => {
        const texts = getStatusTexts();
        if (failed) return texts.statusCheckFailed || 'Check failed';
        return hasUpdate ? (texts.statusUpdateAvailable || 'Update available') : (texts.statusUpToDate || 'Up to date');
    };

    /** @param {Array<string>} parts */
    const bracketStatus = (parts) => `[${parts.filter(Boolean).join(' · ')}]`;

    /**
     * ⭐⭐⭐ **状态点 + 「立即更新」的可点性,由同一个纯函数给**。
     *
     * ⛔ 判据在 [`updateRowState`](./update-action-state.js) 里,**不在这里重算**:
     * 括号里的文字和点的颜色一旦各算一遍,迟早说两句话(本仓最贵的一类缺陷)。
     *
     * ⚠ 而那个纯函数的要害是「没有可更新 ≠ 确定已最新」—— 检查失败时按钮**必须**留着,
     * 那是唯一的重试路径。这道理与同日「清除」那道闸逐字相同。
     *
     * @param {string} dotId
     * @param {HTMLElement|null} btn
     * @param {import('./update-action-state.js').UpdateRowInput} input
     */
    const applyUpdateRow = (dotId, btn, input) => {
        const st = updateRowState(input);
        const dot = document.getElementById(dotId);
        if (dot) {
            dot.style.color = UPDATE_TONE_COLOR[st.tone];
            dot.classList.toggle('svc-dot--pulse', st.pulse);
        }
        if (!btn) return;
        if (btn instanceof HTMLButtonElement) btn.disabled = !st.enabled;
        btn.classList.toggle('opacity-40', !st.enabled);
        btn.classList.toggle('cursor-not-allowed', !st.enabled);
        lastUpdateRowInput.set(btn, input);
        applyUpdateTitle(btn, input);
    };

    /**
     * 每个更新按钮最近一次的输入 —— 切换语言时只按它重写悬停提示(不碰可点状态;
     * 以前切换语言整行重算,J15 改成只重画文字后,提示就停在旧语言)。
     * @type {Map<HTMLElement, import('./update-action-state.js').UpdateRowInput>}
     */
    const lastUpdateRowInput = new Map();

    /** @param {HTMLElement} btn @param {import('./update-action-state.js').UpdateRowInput} input */
    const applyUpdateTitle = (btn, input) => {
        const st = updateRowState(input);
        // ⭐ 灰掉必须说明为什么 —— 而「检查中」与「已是最新」给用户的下一步不同,
        //   所以只有后者挂提示(前者一秒就过去了,挂了反而闪)。
        const hint = st.blockedBecauseUpToDate ? (getStatusTexts().statusUpToDateHint || 'Already up to date') : '';
        // 网络操作进行中按钮挂着「进行中」说明 —— 这时写进暂存位,忙完由 `markBusyWhileNetworkUpdating` 还原。
        if (btn.dataset.titleBeforeBusy !== undefined) {
            btn.dataset.titleBeforeBusy = hint;
        } else if (hint) {
            btn.title = hint;
        } else {
            btn.removeAttribute('title');
        }
    };

    const loadCoreVersion = async () => {
        try {
            currentCoreVersion = await invoke(COMMANDS.GET_CORE_VERSION);
        } catch (err) {
            settingsLogger.error('Failed to get core version', err);
            currentCoreVersion = '';
        }
    };

    /**
     * 系统组件里那份内核的版本 —— 只在与应用自带那份**不同**时显示(更新后系统组件没重装成功,
     * TUN 经系统组件运行时跑的仍是旧内核)。没装系统组件 / 查询失败 ⇒ 不显示。
     * @returns {Promise<string>}
     */
    const serviceCorePart = async () => {
        /** @type {string|null} */
        const serviceVersion = await invoke(COMMANDS.GET_SERVICE_CORE_VERSION).catch(() => null);
        shownServiceCoreVersion = '';
        if (!serviceVersion || !currentCoreVersion) return '';
        if (normalizeVersion(serviceVersion) === normalizeVersion(currentCoreVersion)) return '';
        shownServiceCoreVersion = serviceVersion;
        return serviceCoreLabel();
    };
    /** 要显示的系统组件内核版本(原始值);文字按当前语言现拼。 */
    let shownServiceCoreVersion = '';
    const serviceCoreLabel = () => (shownServiceCoreVersion
        ? `${getStatusTexts().statusServiceCore || 'System component core'} ${formatVersionLabel(shownServiceCoreVersion)}`
        : '');

    /**
     * ⭐ 按最近一次检查的结果写内核行的文字 —— 不联网、不起进程、不碰按钮。
     * 以前切换语言就重跑整个检查:联网一次、起两次 `mihomo -v`,还把正在更新的「立即更新」按钮恢复成可点。
     */
    const paintCoreStatusText = () => {
        if (!coreUpdateStatusText) return;
        const texts = getStatusTexts();
        if (lastCoreRow.checking) {
            coreUpdateStatusText.textContent = bracketStatus([texts.checking || 'Checking...']);
        } else if (lastCoreRow.failed) {
            coreUpdateStatusText.textContent = bracketStatus([
                `${texts.statusCurrent || 'Current'} ${formatVersionLabel(currentCoreVersion)}`,
                serviceCoreLabel(),
                formatUpdateState(false, true),
            ]);
        } else {
            const versionText = coreHasUpdate
                ? `${formatVersionLabel(currentCoreVersion)} → ${formatVersionLabel(latestCoreUpdateInfo?.version)}`
                : formatVersionLabel(currentCoreVersion);
            coreUpdateStatusText.textContent = bracketStatus([
                versionText,
                serviceCoreLabel(),
                formatStatusDate(latestCoreUpdateInfo?.published_at),
                formatUpdateState(coreHasUpdate),
            ]);
        }
    };

    /** 内核行最近一次检查(给「失败的行自动重查」用)。 */
    const coreCheck = { failed: false, checking: false, at: 0 };
    const refreshCoreUpdateStatus = async () => {
        coreCheck.at = Date.now();
        coreCheck.checking = true;
        try {
            const info = await checkCoreUpdateOnce();
            coreCheck.failed = info === null;
            return info;
        } catch (err) {
            coreCheck.failed = true;
            throw err;
        } finally {
            coreCheck.checking = false;
        }
    };
    const checkCoreUpdateOnce = async () => {
        applyCoreRow({ checking: true });
        paintCoreStatusText();
        if (!currentCoreVersion) await loadCoreVersion();
        await serviceCorePart();
        try {
            latestCoreUpdateInfo = await invoke(COMMANDS.GET_LATEST_VERSION);
            coreHasUpdate = !!latestCoreUpdateInfo?.version
                && normalizeVersion(latestCoreUpdateInfo.version) !== normalizeVersion(currentCoreVersion);
            applyCoreRow({ hasUpdate: coreHasUpdate });
            paintCoreStatusText();
            return latestCoreUpdateInfo;
        } catch (err) {
            settingsLogger.warn('Failed to get latest core version', err);
            latestCoreUpdateInfo = null;
            coreHasUpdate = false;
            // ⭐ 失败 ⇒ 结论**未知**,按钮留着(唯一的重试路径),点用警示色而不是灰色。
            applyCoreRow({ failed: true });
            paintCoreStatusText();
            return null;
        }
    };

    /**
     * Geo 行最近一次的检查结果。`'checking'` = 正在查;`'failed'` = 查询本身失败;否则是后端回的状态。
     * @type {'checking' | 'failed' | Record<string, any>}
     */
    let lastGeoStatus = 'checking';

    /**
     * 按 `lastGeoStatus` 写 GeoIP 库 / 分流规则库两行的文字(不联网、不碰按钮)。
     * ⭐ 两行各看各的文件(`status.geoip` / `status.geosite`);不再显示上游的标签名
     * (MetaCubeX 固定叫 `latest`,不是版本号,G5)。
     */
    function paintGeoStatusText() {
        const texts = getStatusTexts();
        const status = lastGeoStatus;
        /** @type {Array<[HTMLElement|null, string]>} */
        const rows = [[geoIpStatusText, 'geoip'], [geoStatusText, 'geosite']];
        for (const [el, key] of rows) {
            if (!el) continue;
            if (status === 'checking') {
                el.textContent = bracketStatus([texts.checking || 'Checking...']);
                continue;
            }
            if (status === 'failed') {
                el.textContent = bracketStatus([formatUpdateState(false, true)]);
                continue;
            }
            const file = status[key] || {};
            // ⭐ 已下载、内核还在用旧的 ⇒ 说清楚,并显示「立即生效」。
            const state = !file.present
                ? (texts.statusMissing || 'Missing')
                : file.pending_restart
                    ? (texts.statusGeoPending || 'Downloaded — takes effect after the core restarts')
                    : formatUpdateState(!!file.has_update, !!file.check_error);
            el.textContent = bracketStatus([
                `${texts.statusLocalUpdated || 'Local'} ${formatStatusDate(file.local_updated_at)}`,
                `${texts.statusLatest || 'Latest'} ${formatStatusDate(status.latest_published_at)}`,
                state,
            ]);
        }
        const pending = typeof status === 'object' && !!status.pending_restart;
        document.getElementById('apply-geo-btn')?.classList.toggle('hidden', !pending);
    }

    /**
     * ⭐ AdGuard 那一行最近一次读到的状态。`null` = 还没读到;`'failed'` = 读不到。
     * @type {null | 'failed' | Record<string, any>}
     */
    let lastRuleData = null;
    const adguardToggle = /** @type {HTMLInputElement|null} */ (document.getElementById('setting-adguard-enabled'));
    const adguardAutoToggle = /** @type {HTMLInputElement|null} */ (document.getElementById('setting-adguard-auto-update'));
    const updateAdguardBtn = document.getElementById('update-adguard-btn');
    /** @type {{ setValue: Function, getValue: Function }|null|undefined} */
    let adguardIntervalDropdown = null;
    // 先按设置画开关(不等后端的状态);状态回来后以它为准(`paintAdguardRow`)。
    if (adguardToggle) adguardToggle.checked = !!settings.adguard_enabled;
    if (adguardAutoToggle) adguardAutoToggle.checked = settings.adguard_auto_update !== false;

    /** 按 `lastRuleData` 写 AdGuard 那一行(不联网):开关、状态文字、自动更新开关与间隔。 */
    function paintAdguardRow() {
        const el = document.getElementById('adguard-status-text');
        if (!el) return;
        const texts = getStatusTexts();
        if (lastRuleData === 'failed') {
            el.textContent = bracketStatus([formatUpdateState(false, true)]);
            return;
        }
        const s = lastRuleData;
        if (!s) {
            el.textContent = bracketStatus([texts.checking || 'Checking...']);
            return;
        }
        if (adguardToggle) adguardToggle.checked = !!s.enabled;
        if (adguardAutoToggle) adguardAutoToggle.checked = s.auto_update !== false;
        adguardIntervalDropdown?.setValue(String(s.interval_hours || 24));
        const state = !s.enabled
            ? (texts.adguardOff || 'Off')
            : !s.ready
                ? (texts.statusMissing || 'Missing')
                : s.pending_restart
                    ? (texts.statusGeoPending || 'Downloaded — takes effect after the core restarts')
                    : s.last_error
                        ? (texts.ruleListUpdateFailed || 'Last update failed')
                        : (texts.statusUpToDate || 'Up to date');
        const parts = s.ready
            ? [
                `${texts.statusLocalUpdated || 'Local'} ${formatStatusDate(s.file_updated)}`,
                String(texts.ruleListCount || '@@count@@ domains').replace('@@count@@', Number(s.block || 0).toLocaleString()),
                state,
            ]
            : [state];
        el.textContent = bracketStatus(parts);
        if (s.last_error) el.title = String(s.last_error);
        else el.removeAttribute('title');
    }

    async function refreshRuleDataRow() {
        try {
            lastRuleData = /** @type {any} */ (await invoke(COMMANDS.NODES.RULE_DATA_OVERVIEW));
        } catch (err) {
            settingsLogger.warn('Failed to get rule list status', err);
            lastRuleData = 'failed';
        }
        paintAdguardRow();
    }

    // ⭐ D14:开关 ⇒ 全部节点分组与组合订阅一起重新生成(打开时还没下载就先下载);正在用的那份变了由
    //   `profiles-regenerated` 的唯一监听重载(后端发)。
    adguardToggle?.addEventListener('change', async () => {
        const next = adguardToggle.checked;
        adguardToggle.disabled = true;
        try {
            const res = /** @type {any} */ (await invoke(COMMANDS.NODES.RULE_DATA_SET_ADGUARD, { enabled: next }));
            lastRuleData = res?.view || lastRuleData;
            if (res?.error) showNotification(withDetail(i18nT('adguardFirstDownloadFailed'), res.error), 'warning');
            else showNotification(i18nT(next ? 'adguardTurnedOn' : 'adguardTurnedOff'), 'success');
        } catch (err) {
            adguardToggle.checked = !next;
            showNotification(withDetail(i18nT('saveFailed'), err), 'error');
        } finally {
            adguardToggle.disabled = false;
            paintAdguardRow();
        }
    });

    // 「立即更新」:只下载(不重启内核);换了文件 ⇒ 「立即生效」出现(与分流规则库同一个)。
    if (updateAdguardBtn) markBusyWhileNetworkUpdating(updateAdguardBtn);
    updateAdguardBtn?.addEventListener('click', async () => {
        const spinner = document.getElementById('adguard-spinner');
        spinner?.classList.remove('hidden');
        updateAdguardBtn.classList.add('opacity-50', 'pointer-events-none');
        try {
            lastRuleData = /** @type {any} */ (await invoke(COMMANDS.NODES.RULE_DATA_UPDATE));
            showNotification(i18nT('adguardUpdated'), 'success');
        } catch (err) {
            showNotification(withDetail(i18nT('ruleListUpdateFailedNotif'), err), 'error');
            await refreshRuleDataRow();
        } finally {
            spinner?.classList.add('hidden');
            updateAdguardBtn.classList.remove('opacity-50', 'pointer-events-none');
            paintAdguardRow();
            void refreshGeoStatus();
        }
    });

    // ⭐ M7:AdGuard 自己的自动更新开关 + 间隔(与分流规则库各算各的到期时间,共用下载锁)。
    adguardAutoToggle?.addEventListener('change', async () => {
        const next = adguardAutoToggle.checked;
        try {
            await invoke(COMMANDS.PATCH_SETTINGS, { patch: { adguard_auto_update: next } });
            invalidateSettingsCache();
        } catch (err) {
            adguardAutoToggle.checked = !next;
            showNotification(withDetail(i18nT('saveFailed'), err), 'error');
        }
    });
    adguardIntervalDropdown = initCustomDropdown({
        wrapId: 'adguard-interval-wrap',
        triggerId: 'adguard-interval-trigger',
        menuId: 'adguard-interval-menu',
        labelId: 'adguard-interval-label',
        selectId: 'adguard-interval-select',
        /** @param {string} val */
        onChange: async (val) => {
            const hours = Number(val) || 24;
            try {
                await invoke(COMMANDS.PATCH_SETTINGS, { patch: { adguard_update_interval_hours: hours } });
                invalidateSettingsCache();
            } catch (err) {
                showNotification(withDetail(i18nT('saveFailed'), err), 'error');
                await refreshRuleDataRow();
            }
        },
    });
    adguardIntervalDropdown?.setValue(String(settings.adguard_update_interval_hours || 24));
    // 后台自动更新之后 ⇒ 刷新这一行(与「立即生效」)。
    void listen('rule-data-changed', () => { void refreshRuleDataRow(); void refreshGeoStatus(); });

    /** Geo 行最近一次检查(给「失败的行自动重查」用;失败 = 查询本身失败,或后端回了 `check_error`)。 */
    const geoCheck = { checking: false, at: 0 };
    const geoCheckFailed = () => lastGeoStatus === 'failed'
        || (typeof lastGeoStatus === 'object' && !!lastGeoStatus?.check_error);
    async function refreshGeoStatus() {
        geoCheck.at = Date.now();
        geoCheck.checking = true;
        try {
            await checkGeoStatusOnce();
        } finally {
            geoCheck.checking = false;
        }
    }

    async function checkGeoStatusOnce() {
        void refreshRuleDataRow();
        lastGeoStatus = 'checking';
        paintGeoStatusText();
        applyUpdateRow('geo-update-dot', updateGeoBtn, { checking: true });
        try {
            const status = /** @type {any} */ (await invoke(COMMANDS.GET_GEO_STATUS));
            lastGeoStatus = status;
            paintGeoStatusText();
            const missing = !status.geoip_present || !status.geosite_present;
            // ⭐ `missing`(geo 文件不在盘上)必须当成「有东西要下」——
            //   此时 `has_update` 可能为假,而按钮恰恰是修复它的唯一入口。
            applyUpdateRow('geo-update-dot', updateGeoBtn, {
                failed: !!status.check_error, hasUpdate: !!status.has_update || missing,
            });
        } catch (err) {
            settingsLogger.warn('Failed to get Geo status', err);
            lastGeoStatus = 'failed';
            paintGeoStatusText();
            applyUpdateRow('geo-update-dot', updateGeoBtn, { failed: true });
        }
    }

    // 不再 `await loadCoreVersion()` —— 它起一次 `mihomo -v`,以前挡住了本函数后半段的接线和整个启动尾部;
    //   `refreshCoreUpdateStatus` 发现没有版本号时会自己去取。
    void refreshCoreUpdateStatus();
    void refreshGeoStatus();

    // ---- App version · ⭐ 在线更新(不带在线更新的平台显示「暂不支持应用内更新」)----
    // 只提示、不弹窗:方括号里的状态词 + 与内核 / GeoIP 行同一套的圆点与「立即更新」。
    // 状态词与可点性都在 `app-update-state.js`(纯函数);这里只调命令与画。
    const appVersionText = document.getElementById('app-version-text');
    const appUpdateActions = document.getElementById('app-update-actions');
    const appUpdateBtn = /** @type {HTMLButtonElement|null} */ (document.getElementById('app-update-btn'));
    let appVersionValue = '';
    let appUpdatesSupported = false;
    /** @type {import('./app-update-state.js').AppUpdateState} */
    let appUpdate = { phase: 'idle' };
    const paintAppVersion = () => {
        if (appVersionText) {
            appVersionText.textContent = bracketStatus(
                appVersionParts({ version: appVersionValue, supported: appUpdatesSupported, state: appUpdate }, getStatusTexts()),
            );
        }
        appUpdateActions?.classList.toggle('hidden', !appUpdatesSupported);
        if (appUpdatesSupported) applyUpdateRow('app-update-dot', appUpdateBtn, appUpdateRowInput(appUpdate));
    };
    let appCheckAt = 0;
    const checkAppUpdate = async () => {
        if (!appUpdatesSupported || isBusy(appUpdate.phase)) return;
        appCheckAt = Date.now();
        appUpdate = { phase: 'checking' };
        paintAppVersion();
        try {
            const result = /** @type {{ latest?: string|null }} */ (await invoke(COMMANDS.APP_UPDATE_CHECK));
            appUpdate = result?.latest ? { phase: 'available', latest: result.latest } : { phase: 'latest' };
        } catch (err) {
            settingsLogger.warn('App update check failed', err);
            appUpdate = { phase: 'failed' };
        }
        paintAppVersion();
    };
    const installAppUpdate = async () => {
        appUpdate = { ...appUpdate, phase: 'downloading', percent: 0 };
        paintAppVersion();
        try {
            // Windows:安装程序接手后进程结束;macOS:装好后重启进新版本 —— 正常情况下这里不会返回。
            await invoke(COMMANDS.APP_UPDATE_INSTALL);
        } catch (err) {
            settingsLogger.warn('App update download failed', err);
            appUpdate = { phase: 'downloadFailed' };
            paintAppVersion();
        }
    };
    if (appUpdateBtn) {
        appUpdateBtn.onclick = () => {
            if (isBusy(appUpdate.phase)) return;
            // 有新版本 ⇒ 下载安装;其余(还没查 / 查失败 / 下载失败)⇒ 再查一次
            void (appUpdate.phase === 'available' ? installAppUpdate() : checkAppUpdate());
        };
    }
    void listen(EVT_APP_UPDATE_PROGRESS, (/** @type {any} */ event) => {
        if (appUpdate.phase !== 'downloading' && appUpdate.phase !== 'installing') return;
        const percent = downloadPercent(event?.payload?.downloaded, event?.payload?.total);
        appUpdate = { ...appUpdate, phase: percent === 100 ? 'installing' : 'downloading', percent };
        paintAppVersion();
    });
    try {
        appVersionValue = String(await invoke(COMMANDS.GET_APP_VERSION));
    } catch {
        appVersionValue = '';
    }
    // 问不到 ⇒ 当作不带在线更新(不发检查)
    appUpdatesSupported = (await invoke(COMMANDS.APP_UPDATE_SUPPORTED).catch(() => false)) === true;
    paintAppVersion();
    if (appUpdatesSupported) {
        setTimeout(() => void checkAppUpdate(), CHECK_DELAY_MS);
        setInterval(() => void checkAppUpdate(), CHECK_INTERVAL_MS);
    }
    // 打开「内核与更新」子页时还没查过 ⇒ 立刻查,不让用户对着「还没查」的灰点等那 60 秒。
    Bus.on(Events.SETTINGS_PANEL_SHOWN, (/** @type {unknown} */ key) => {
        if (key === 'settingsCoreUpdates' && appUpdate.phase === 'idle') void checkAppUpdate();
        if (key === 'settingsCoreUpdates') recheckFailedRows(RECHECK_ON_OPEN_MS, true);
    });
    /**
     * ⭐ 检查失败的行再查一次 —— 内核(重新)启动之后、打开「内核与更新」子页时(由 `shouldRecheck` 定)。
     * 以前只在启动时查一次,那一刻的失败会一直挂着「检查失败」。应用版本一行只在打开子页时重查(它不依赖内核)。
     * @param {number} minGapMs @param {boolean} withApp
     */
    function recheckFailedRows(minGapMs, withApp) {
        const now = Date.now();
        if (shouldRecheck({ failed: coreCheck.failed, checking: coreCheck.checking, at: coreCheck.at }, now, minGapMs)) {
            void refreshCoreUpdateStatus();
        }
        if (shouldRecheck({ failed: geoCheckFailed(), checking: geoCheck.checking, at: geoCheck.at }, now, minGapMs)) {
            void refreshGeoStatus();
        }
        if (withApp && shouldRecheck({ failed: appUpdate.phase === 'failed', checking: isBusy(appUpdate.phase), at: appCheckAt }, now, minGapMs)) {
            void checkAppUpdate();
        }
    }
    Bus.on(Events.CORE_RESTARTED, () => recheckFailedRows(RECHECK_AFTER_RESTART_MS, false));
    // 内核 / Geo / 应用版本这三行是脚本拼出来的文字,切换语言后跟着重画。
    // 只重画文字(按最近一次检查的结果),不重新检查 —— 见 `paintCoreStatusText`。
    Bus.on(Events.LANGUAGE_CHANGED, () => {
        paintCoreStatusText();
        paintGeoStatusText();
        paintAdguardRow();
        for (const [btn, input] of lastUpdateRowInput) applyUpdateTitle(btn, input);
        paintAppVersion();
    });

    loadSettingsFromCore();

    // ---- Auto-update check ----
    /**
     * @param {string} latestVersion
     * @param {string} downloadUrl
     */
    const performCoreUpdate = async (latestVersion, downloadUrl) => {
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
        const confirmed = await showConfirmModal(t.notifUpdateFound, latestVersion);
        if (confirmed) {
            showNotification(t.notifUpdating);
            /** @type {any} */
            const updateResult = await invoke(COMMANDS.UPDATE_CORE, {
                url: downloadUrl,
            });
            const coreResult = updateResult?.core;
            if (coreResult) {
                // Service mode (Path B): no port/secret — the GUI reaches the SYSTEM core
                // over the external-controller-pipe. See Docs/客户端/62 §十六.
                if (coreResult.api_mode === 'service') {
                    setApiMode('service');
                } else {
                    setApiMode('sidecar');
                    setBaseUrl(`http://127.0.0.1:${coreResult.port}`);
                    setWsBaseUrl(`ws://127.0.0.1:${coreResult.port}`);
                    setSecret(coreResult.secret);
                    setWsSecret(coreResult.secret);
                }

                // Reuse the main lifecycle's single traffic handle and callbacks.
                Bus.emit(Events.CORE_RESTARTED);
            }

            if (updateResult?.outcome === 'partial_success') {
                // 以前直接显示后端的英文原文(macOS 上还写着「UAC」)。现在按结果分类给翻译后的说法,
                //   原文作为细节写进运行日志。
                const tNow = getStatusTexts();
                showNotification(coreUpdatePartialMessage(updateResult, tNow, isMac() ? 'macos' : 'windows'), 'warning');
                if (updateResult.warning) addAppMessage('info', `[core update] ${updateResult.warning}`);
            } else {
                showNotification(t.notifUpdateSuccess, 'success');
            }
            // 更新已经成功,下面只是把界面状态刷到最新 —— 出错不能落到外层说成「内核更新失败」。
            try {
                await loadCoreVersion();
                await refreshCoreUpdateStatus();
                if (coreResult) await syncCoreConfig();
                await reauthorizeLinuxTunAfterCoreUpdate(getStatusTexts());
            } catch (refreshErr) {
                showNotification(withDetail(i18nT('coreUpdatedRefreshFailed'), refreshErr), 'warning');
            }
        }
    };

    // 内核「立即更新」——**版本检查是自动的,更新永远是手动的**。
    // 进入本页时 `refreshCoreUpdateStatus()` 已经查过一遍(见上方无条件调用),状态就写在行内;
    // 这个按钮只负责「装」。之所以点下去还会先查一次:上次查可能失败(状态显示「远端暂不可达」),
    // 不重查就没有 download_url 可用,用户也没有别的重试入口。
    //
    // 原来这个按钮标的是「检查更新」却会直接下载安装 —— 标签与行为不符;现在标签改成「立即更新」,
    // 行为不变,名实一致。旁边那个「自动检查内核更新」开关已删:`settings.auto_update` 在 Rust 侧
    // 零读取点,拨它什么都不会发生(它甚至还会提示「重启后生效」)。
    if (checkUpdateBtn) {
        const coreSpinner = document.getElementById('core-update-spinner');
        checkUpdateBtn.onclick = async () => {
            if (checkUpdateBtn.disabled) return;
            checkUpdateBtn.disabled = true;
            coreSpinner?.classList.remove('hidden');

            try {
                const t = /** @type {any} */ (translations)[appStore.get('currentLang')];

                showNotification(t.notifUpdateCheck);

                // This button checks the mihomo core only; the app itself updates from the
                // "Current version" row (app-update-state.js).
                const latest = await refreshCoreUpdateStatus();
                // 检查失败(`latest === null`)以前落到下面那句「当前已是最新版本」。
                if (!latest) {
                    showNotification(t.notifUpdateCheckFailed || "Couldn't reach the update server — the core version was not checked. Try again later.", 'error');
                    return;
                }
                const hasUpdate = !!latest?.version && coreHasUpdate;

                if (!hasUpdate || !latest?.version || !latest?.download_url) {
                    showNotification(t.notifNoUpdate, 'success');
                    return;
                }

                await performCoreUpdate(latest.version, latest.download_url);
            } catch (err) {
                const error = toError(err);
                showNotification(withDetail(i18nT('coreUpdateFailed'), error), 'error');
            } finally {
                coreSpinner?.classList.add('hidden');
                // 按最近一次检查的结论恢复(已是最新 ⇒ 仍然灰、不可点;失败 / 有更新 ⇒ 可点)。
                applyCoreRow(lastCoreRow);
            }
        };
    }

    // --- Smart Proxy Selector ---
    const smartToggle = /** @type {HTMLInputElement|null} */ (document.getElementById('smart-toggle'));
    const smartConfigBtn = document.getElementById('smart-config-btn');

    if (smartToggle) {
        // Initialize from backend smart config, fallback to localStorage for migration
        const initSmartEnabled = async () => {
            try {
                /** @type {any} */
                const config = await prism.smartConfig();
                smartToggle.checked = config.enabled ?? localStorage.getItem('smartEnabled') === 'true';
            } catch {
                smartToggle.checked = localStorage.getItem('smartEnabled') === 'true';
            }
            document.documentElement.style.setProperty('--smart-enabled', smartToggle.checked ? '1' : '0');
        };

        smartToggle.onchange = async () => {
            const previous = !smartToggle.checked;
            smartToggle.disabled = true;
            try {
                /** @type {any} */
                const config = await prism.smartConfig();
                config.enabled = smartToggle.checked;
                await prism.smartConfigSave(config);
                // Always sync to localStorage as fallback for migration scenarios
                localStorage.setItem('smartEnabled', String(smartToggle.checked));
            } catch (err) {
                // 以前只写日志,开关停在新位置 —— 看起来改成功了,重启后又回去。
                settingsLogger.error('[smart] Failed to persist enabled state:', err);
                smartToggle.checked = previous;
                const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
                showNotification(withDetail(t.saveFailed || 'Failed to save', err), 'error');
            } finally {
                smartToggle.disabled = false;
            }
            document.documentElement.style.setProperty('--smart-enabled', smartToggle.checked ? '1' : '0');
            // smart 开关写的是 prism 的 smartConfig,不进 run_config 的代理面 ⇒ 空集。
            Bus.emit(Events.CONFIG_UPDATED, { changedFields: [] });
        };

        // Important: initialize smartToggle.checked BEFORE wiring auto-test toggle state.
        // Otherwise auto-test may be disabled/cleared on startup due to a race.
        await initSmartEnabled();
    }

    // Smart Auto-Test toggle
    const autoTestToggle = /** @type {HTMLInputElement|null} */ (document.getElementById('smart-auto-test-toggle'));
    if (autoTestToggle) {
        // settings.json is the truth source; migrate any legacy localStorage value.
        let autoTestOn = settings.smart_auto_test === true;
        if (settings.smart_auto_test == null) {
            const legacyAutoTest = localStorage.getItem('smartAutoTest');
            if (legacyAutoTest != null) {
                autoTestOn = legacyAutoTest === 'true';
                saveSetting('smart_auto_test', autoTestOn);
                try { localStorage.removeItem('smartAutoTest'); } catch { /* ignore */ }
            }
        }
        autoTestToggle.checked = autoTestOn;
        setSmartAutoTestEnabled(autoTestOn);
        // Disable auto-test toggle when smart is off
        const syncAutoTestState = () => {
            const smartOn = smartToggle?.checked ?? false;
            autoTestToggle.disabled = !smartOn;
            autoTestToggle.closest('.flex')?.classList.toggle('opacity-50', !smartOn);
            if (!smartOn && autoTestToggle.checked) {
                autoTestToggle.checked = false;
                setSmartAutoTestEnabled(false);
                saveSetting('smart_auto_test', false);
                stopSmartAutoTest();
            }
        };
        syncAutoTestState();

        autoTestToggle.onchange = async () => {
            if (autoTestToggle.disabled) {
                return;
            }
            const enabled = autoTestToggle.checked;
            autoTestToggle.disabled = true;
            // 以前保存结果被丢弃 —— 失败时界面说开着、调度也在跑,重启后却是关的。
            const r = await saveSetting('smart_auto_test', enabled);
            autoTestToggle.disabled = !(smartToggle?.checked ?? false);
            if (!r.ok) {
                autoTestToggle.checked = !enabled;
                const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
                showNotification(t.saveFailed || 'Failed to save', 'error');
                return;
            }
            setSmartAutoTestEnabled(enabled);
            if (enabled) {
                startSmartAutoTest();
            } else {
                stopSmartAutoTest();
            }
        };

        // Re-sync when smart toggle changes (must be set after smartToggle.onchange)
        if (smartToggle && !/** @type {any} */(smartToggle)._onchangeWrapped) {
            /** @type {any} */(smartToggle)._onchangeWrapped = true;
            const origSmartOnChange = /** @type {((e?: Event) => any) | null | undefined} */ (smartToggle.onchange);
            smartToggle.onchange = async (e) => {
                if (origSmartOnChange) {
                    try {
                        await origSmartOnChange.call(smartToggle, e);
                    } catch (err) {
                        // eslint-disable-next-line no-console
                        console.error('Error in smart toggle change handler:', err);
                    }
                }
                (async () => {
                    try {
                        await syncAutoTestState();
                    } catch (err) {
                        // eslint-disable-next-line no-console
                        console.error('Error syncing auto test state:', err);
                    }
                })();
            };
        }
    }

    // Smart config modal (replaces inline expandable panel)
    if (smartConfigBtn) {
        smartConfigBtn.onclick = async () => {
            /** @type {Record<string, any>} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')] ?? {};

            // Load current config
            /** @type {any} */
            let config = {};
            try {
                config = await prism.smartConfig();
            } catch (err) {
                // ⭐ 读不出来就不开对话框。以前照样打开、按空对象保存 —— 后端把缺的字段补成默认值,
                //   `proxy_groups`、评分方式与调度间隔都被冲掉。
                settingsLogger.error('[smart] Failed to load config:', err);
                showNotification(withDetail(i18nT('smartConfigLoadFailed'), err), 'error');
                // 文件坏了时以前这里是唯一的修复入口(保存即覆盖)—— 留着,但要用户明确同意。
                const reset = await showConfirmModal(
                    t.smartConfigResetTitle || 'Reset the node-scoring settings?',
                    t.smartConfigResetConfirm || 'The saved settings could not be read. Open them with the default values? Saving will replace the saved settings.',
                );
                if (!reset) return;
                config = {};
            }
            // 按 smart.toml 的真实嵌套结构取值(以前读扁平字段名,框里永远是默认值)。
            const fields = readSmartFields(config);

            // P2:直迁 dialog.open —— 6 数值参数移入 body,Done 走 footer action(无内嵌下拉)。
            await dialog.open({
                title: t.smartProxyConfigTitle || 'Smart Proxy Settings',
                size: 'lg',
                body: (bodyEl) => {
                    bodyEl.classList.add('space-y-5');
                    // eslint-disable-next-line no-unsanitized/property -- i18n 键 + 静态标记
                    bodyEl.innerHTML = `
                    <div class="grid grid-cols-2 gap-4">
                        <div class="flex flex-col gap-1.5">
                            <label class="text-2xs text-[var(--text-muted)] font-normal">${t.smartProxyWeightLatency || 'Latency Weight'}</label>
                            <input id="smart-weight-latency" type="number" step="0.1" min="0" max="1" value="${fields.latencyWeight}" class="input-mono text-xs">
                        </div>
                        <div class="flex flex-col gap-1.5">
                            <label class="text-2xs text-[var(--text-muted)] font-normal">${t.smartProxyWeightSuccess || 'Success Rate Weight'}</label>
                            <input id="smart-weight-success" type="number" step="0.1" min="0" max="1" value="${fields.successWeight}" class="input-mono text-xs">
                        </div>
                        <div class="flex flex-col gap-1.5">
                            <label class="text-2xs text-[var(--text-muted)] font-normal">${t.smartProxyWeightStability || 'Stability Weight'}</label>
                            <input id="smart-weight-stability" type="number" step="0.1" min="0" max="1" value="${fields.stabilityWeight}" class="input-mono text-xs">
                        </div>
                        <div class="flex flex-col gap-1.5">
                            <label class="text-2xs text-[var(--text-muted)] font-normal">${t.smartProxyHalfLife || 'Half-life (hours)'}</label>
                            <input id="smart-half-life" type="number" step="0.5" min="0.1" value="${fields.halfLifeHours}" class="input-mono text-xs">
                        </div>
                        <div class="flex flex-col gap-1.5">
                            <label class="text-2xs text-[var(--text-muted)] font-normal">${t.smartProxyMinInterval || 'Min Test Interval (s)'}</label>
                            <input id="smart-min-interval" type="number" min="10" value="${fields.minIntervalSecs}" class="input-mono text-xs">
                        </div>
                        <div class="flex flex-col gap-1.5">
                            <label class="text-2xs text-[var(--text-muted)] font-normal">${t.smartProxyMaxInterval || 'Max Test Interval (s)'}</label>
                            <input id="smart-max-interval" type="number" min="60" value="${fields.maxIntervalSecs}" class="input-mono text-xs">
                        </div>
                    </div>
                    `;

                    // Save on input change (debounced)
                    const inputs = /** @type {NodeListOf<HTMLInputElement>} */ (bodyEl.querySelectorAll('input[type="number"]'));
                    const saveConfig = debounce(async () => {
                        try {
                            /** @param {string} id @param {number} fallback */
                            const readNum = (id, fallback) => {
                                const v = parseFloat(/** @type {HTMLInputElement|null} */ (bodyEl.querySelector(id))?.value ?? '');
                                return Number.isFinite(v) ? v : fallback;
                            };
                            // 写回嵌套结构、保留其余字段,并带上开关此刻的状态
                            // (以前写扁平字段 + 不带 enabled ⇒ smart.toml 被写成默认值且被关闭)。
                            const configJson = applySmartFields(config, {
                                latencyWeight: readNum('#smart-weight-latency', fields.latencyWeight),
                                successWeight: readNum('#smart-weight-success', fields.successWeight),
                                stabilityWeight: readNum('#smart-weight-stability', fields.stabilityWeight),
                                halfLifeHours: readNum('#smart-half-life', fields.halfLifeHours),
                                minIntervalSecs: readNum('#smart-min-interval', fields.minIntervalSecs),
                                maxIntervalSecs: readNum('#smart-max-interval', fields.maxIntervalSecs),
                            }, smartToggle?.checked ?? false);
                            config = configJson;
                            await prism.smartConfigSave(configJson);
                        } catch (err) {
                            settingsLogger.error('[smart] Failed to save config:', err);
                        }
                    }, 500);
                    inputs.forEach(input => input.addEventListener('input', /** @type {EventListener} */ (saveConfig)));
                },
                actions: [{ label: t.done || 'Done', variant: 'ghost', value: null }],
            });
        };
    }

    // Initialize log settings modal

    initCopyEnvSettings();

    // Initialize network optimization UI
    initNetworkOptim().catch(() => {});

    // Start smart auto-test scheduler if enabled (sourced from settings.json
    // via the runtime flag set during the auto-test toggle init above).
    const shouldStartAutoTest = getSmartAutoTestEnabled();
    if (shouldStartAutoTest) {
        // Delay to ensure smart toggle state is initialized first
        setTimeout(() => {
            startSmartAutoTest();
        }, 2000);
    }
}

// ---------------------------------------------------------------------------
//  DNS configuration (delegated to dns-shared.js)
// ---------------------------------------------------------------------------
export { DEFAULT_DNS_CONFIG, isValidIPv6, isValidDns, getDnsConfig, applyDnsRewrite, initDnsRewriteToggle };

// ---------------------------------------------------------------------------
//  Public API -- re-exports for other modules
// ---------------------------------------------------------------------------
export { extractNameFromUrl };
