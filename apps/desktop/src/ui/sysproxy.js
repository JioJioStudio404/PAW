// @ts-check
/**
 * System proxy toggle logic.
 * Extracted from ui.js for modularity.
 */

import { getConfig, invoke } from '../api.js';
import { sysproxyLogger } from '../utils/logger.js';
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { translations, currentLang } from '../i18n.js';
import { updateTrayStatus } from './tray.js';
import { appStore } from './state.js';
import { COMMANDS } from '@jiojiopaw/shared';
import * as dialog from './overlay/dialog.js';
import { saveSetting } from './settings-helpers.js';
import { addAppMessage } from '../modules/backend-events.js';
import { isMac, isWindows } from './platform.js';

export async function updateSysProxyUI() {
    const toggle = /** @type {HTMLInputElement|null} */ (document.getElementById('sys-proxy-toggle'));

    try {
        const status = await invoke(COMMANDS.GET_SYS_PROXY_STATUS);
        const isOwned = status?.state === 'owned';

        appStore.set('isSysProxyEnabled', isOwned);

        if (toggle && toggle.checked !== isOwned) {
            toggle.checked = isOwned;
        }
    } catch (err) {
        sysproxyLogger.error('Failed to update sys proxy UI', err);
    }
}

/**
 * Point the OS system proxy at the running core's HTTP-capable port.
 *
 * Shared by the toggle and the startup restore so both resolve the port the same way.
 * Only HTTP-capable ports qualify (mixed / http); a SOCKS port cannot serve as a system
 * HTTP proxy (WinINET would speak HTTP at it), and port 0 means "nothing listening",
 * usually because another program holds it — we do NOT fall back to 7890.
 *
 * @returns {Promise<{ ok: true } | { ok: false, reason: 'no-port' | 'failed', error?: unknown }>}
 */
async function applySystemProxyToCorePort() {
    /** @type {Record<string, any>} */
    let currentConfig;
    try {
        currentConfig = await getConfig();
    } catch (error) {
        return { ok: false, reason: 'failed', error };
    }
    const httpPort = Number(currentConfig?.['mixed-port']) || Number(currentConfig?.port) || 0;
    if (!httpPort) return { ok: false, reason: 'no-port' };

    try {
        await invoke(COMMANDS.ENABLE_SYSPROXY, { server: `127.0.0.1:${httpPort}`, bypass: null });
        return { ok: true };
    } catch (error) {
        return { ok: false, reason: 'failed', error };
    }
}

/**
 * ⭐ **The one executor** for turning the system proxy on/off from a user action.
 *
 * The main-window toggle, the global shortcut (and the tray, in Rust) used to each carry their
 * own copy. The shortcut's copy had drifted twice: it resolved the port with a
 * `socks-port → 7890` fallback (a SOCKS port or a port nobody listens on, handed to WinINET),
 * and it never persisted `sys_proxy_enabled`, so the next launch replayed a stale preference.
 * ⛔ Only this module may invoke `ENABLE_SYSPROXY` / `DISABLE_SYSPROXY`
 * (guard: `sysproxy-single-executor.test.js`).
 *
 * The preference is persisted only after the OS call succeeded — recording a preference we
 * failed to honor would resurrect it on every subsequent start. A failed save does not undo
 * the OS change; it is reported to the app log.
 *
 * @param {boolean} enabled
 * @returns {Promise<{ ok: true } | { ok: false, reason: 'no-port' | 'failed', error?: unknown }>}
 */
export async function setSystemProxy(enabled) {
    if (enabled) {
        const applied = await applySystemProxyToCorePort();
        if (!applied.ok) return applied;
    } else {
        try {
            await invoke(COMMANDS.DISABLE_SYSPROXY);
        } catch (error) {
            return { ok: false, reason: 'failed', error };
        }
    }
    const saved = await saveSetting('sys_proxy_enabled', enabled);
    if (!saved.ok) {
        const tp = /** @type {any} */ (translations)[currentLang] || {};
        addAppMessage('warning', withDetail(enabled ? (tp.sysProxyOnPrefNotSaved || 'System proxy turned on, but the preference could not be saved') : (tp.sysProxyOffPrefNotSaved || 'System proxy turned off, but the preference could not be saved'), saved.error));
    }
    return { ok: true };
}

/**
 * ⭐ After the core's listen ports may have changed, point the system proxy **we own**
 * at the current HTTP port.
 *
 * Nothing did this before: changing the mixed port in Port Settings (or Restore Defaults resetting
 * it) left the OS pointed at the old port — every browser offline while PAW showed "on".
 * Ownership is judged by the marker PAW wrote (the server it last set), so right after a port
 * change the status still reads `owned` — exactly the case this repairs. A proxy someone else
 * installed (`external`) is never touched.
 *
 * If the new config has no HTTP-capable port, leaving the OS on the old port would mean offline,
 * so the proxy is turned off instead (and the preference with it) and the user is told.
 *
 * @returns {Promise<'not-owned' | 'repointed' | 'disabled' | 'failed'>}
 */
export async function repointSystemProxyIfOwned() {
    let status;
    try {
        status = await invoke(COMMANDS.GET_SYS_PROXY_STATUS);
    } catch (err) {
        sysproxyLogger.warn('Failed to read system proxy status before re-pointing', err);
        return 'failed';
    }
    if (status?.state !== 'owned' || !status?.enabled) return 'not-owned';

    const applied = await applySystemProxyToCorePort();
    if (applied.ok) return 'repointed';
    if (applied.reason === 'no-port') {
        const off = await setSystemProxy(false);
        addAppMessage('warning', /** @type {any} */ (translations)[currentLang]?.sysProxyOffNoPort || 'The core no longer listens on an HTTP/mixed port, so the system proxy was turned off.');
        await updateSysProxyUI();
        await updateTrayStatus();
        return off.ok ? 'disabled' : 'failed';
    }
    sysproxyLogger.warn('Failed to re-point the system proxy', applied.error);
    addAppMessage('warning', withDetail(/** @type {any} */ (translations)[currentLang]?.sysProxyRepointFailed || 'Could not point the system proxy at the new port', applied.error));
    return 'failed';
}

/**
 * Re-apply the remembered system-proxy preference at startup.
 *
 * The OS setting is released on quit (`clear_sys_proxy`), which is correct: leaving it
 * pointing at a dead port would take the machine offline. But nothing used to put it
 * back, so the user's choice silently evaporated on every launch.
 *
 * Two constraints are load-bearing:
 *
 *  1. **Ordering** — this runs from `initProxyToggle()`, which `main.js` calls AFTER the
 *     core is up. Earlier and `getConfig()` yields no port, and we would "fail" with a
 *     spurious "no HTTP port available".
 *  2. **Ownership** — only apply when nothing owns the proxy (`state === 'off'`). If
 *     another program installed itself (`state === 'external'`) we leave it alone; the
 *     UI already surfaces that as "External proxy detected". Stealing it would make PAW
 *     the kind of program that fights other proxies on every launch.
 *
 * @param {{ state?: string } | null} status - Freshly read GET_SYS_PROXY_STATUS.
 */
async function restoreSystemProxyPreference(status) {
    if (status?.state !== 'off') return;   // owned (already on) or external (not ours to take)

    let wanted = false;
    try {
        const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
        wanted = settings?.sys_proxy_enabled === true;
    } catch (err) {
        sysproxyLogger.warn('Failed to read the system-proxy preference', err);
        return;
    }
    if (!wanted) return;

    const result = await applySystemProxyToCorePort();
    if (result.ok) {
        sysproxyLogger.info('System proxy restored from the saved preference');
        return;
    }
    // Quiet by design: a failed restore goes to the app log + nav dot, not a toast
    // over a window the user just opened. The preference is kept so the next launch retries.
    sysproxyLogger.warn(`System proxy restore failed (${result.reason})`, result.error);
    addAppMessage(
        'warning',
        result.reason === 'no-port'
            ? (/** @type {any} */ (translations)[currentLang]?.sysProxyRestoreNoPort || 'Could not restore the system proxy: no HTTP/mixed port is listening.')
            : withDetail(/** @type {any} */ (translations)[currentLang]?.sysProxyRestoreFailed || 'Could not restore the system proxy', result.error),
    );
}

export async function initProxyToggle() {
    const toggle = /** @type {HTMLInputElement|null} */ (document.getElementById('sys-proxy-toggle'));

    if (!toggle) return;

    // Fetch initial status
    try {
        let status = await invoke(COMMANDS.GET_SYS_PROXY_STATUS);
        // Re-apply the remembered preference BEFORE painting, so the toggle
        // reflects the restored state rather than flipping under the user a moment later.
        await restoreSystemProxyPreference(status);
        if (status?.state === 'off') {
            status = await invoke(COMMANDS.GET_SYS_PROXY_STATUS);
        }
        toggle.checked = status?.state === 'owned';
        updateSysProxyUI();
        await updateTrayStatus();
    } catch (err) {
        sysproxyLogger.error('Failed to get initial sys proxy status', err);
    }

    toggle.addEventListener('change', async (e) => {
        const target = /** @type {HTMLInputElement} */ (e.target);
        const enabled = target.checked;

        try {
            // The executor also remembers the intent for the next launch.
            const result = await setSystemProxy(enabled);
            if (!result.ok) {
                if (result.reason === 'no-port') {
                    const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[currentLang]);
                    showNotification(t.sysProxyNoHttpPort || 'System proxy needs an available HTTP/Mixed port.', 'error');
                    toggle.checked = false;
                    appStore.set('isSysProxyEnabled', false);
                    return;
                }
                throw result.error;
            }

            const status = await invoke(COMMANDS.GET_SYS_PROXY_STATUS);
            const isOwned = status?.state === 'owned';
            appStore.set('isSysProxyEnabled', isOwned);
                toggle.checked = isOwned;
            // Reactive: bind() and subscribe() in initReactiveBindings() handle UI updates
        } catch (err) {
            sysproxyLogger.error('Failed to set sys proxy', err);
            const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[currentLang]);
            showNotification(withDetail(t.errorPrefix || 'Error', err), 'error');
            toggle.checked = !enabled;
            appStore.set('isSysProxyEnabled', !enabled);
            // Reactive: subscribe() in initReactiveBindings() handles tray updates
        }
    });
}

/**
 * System-proxy bypass list editor.
 *
 * Opens a modal to edit the direct-connect list (one host/pattern per line), persists it
 * to settings.json in canonical comma form, then re-applies the system proxy so a change
 * takes effect immediately when it is currently on. The backend (`enable_sysproxy`) reads
 * the persisted list on every enable path, so passing `bypass: null` here is intentional.
 */
/**
 * ⭐ 一份绕过列表在三端是三种语法(Windows 通配 `192.168.*`;macOS / Linux 认网段 `192.168.0.0/16`),
 * 以前对话框只给 Windows 的例子。示例与说明按平台给;条目里不能有空白、逗号、分号与引号(会被拆开或写坏)。
 * @param {'windows'|'macos'|'linux'} platform
 * @returns {{ desc: string, placeholder: string }} i18n 键
 */
export function bypassCopyKeys(platform) {
    if (platform === 'macos') return { desc: 'sysProxyBypassDescMac', placeholder: 'sysProxyBypassPlaceholderMac' };
    if (platform === 'linux') return { desc: 'sysProxyBypassDescLinux', placeholder: 'sysProxyBypassPlaceholderLinux' };
    return { desc: 'sysProxyBypassDesc', placeholder: 'sysProxyBypassPlaceholder' };
}

/**
 * 不合法的条目(原样返回,供提示)。
 * @param {string[]} entries
 * @returns {string[]}
 */
export function invalidBypassEntries(entries) {
    return entries.filter((entry) => /[\s,;'"]/.test(entry));
}

export function initSysProxyBypassEditor() {
    const btn = document.getElementById('sysproxy-bypass-edit-btn');
    if (!btn) return;

    btn.addEventListener('click', async () => {
        const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[currentLang] || {});

        // Load the persisted canonical (comma) list → one entry per line for editing.
        let currentText = '';
        try {
            /** @type {any} */
            const settings = await invoke(COMMANDS.GET_SETTINGS);
            const raw = settings.sys_proxy_bypass;
            if (typeof raw === 'string') {
                currentText = raw.split(',').map((s) => s.trim()).filter(Boolean).join('\n');
            }
        } catch (err) {
            sysproxyLogger.warn('Failed to load sys_proxy_bypass setting', err);
        }

        /** @type {HTMLTextAreaElement|null} */
        let textarea = null;
        const copy = bypassCopyKeys(isWindows() ? 'windows' : isMac() ? 'macos' : 'linux');
        /** @type {HTMLElement|null} */
        let errorEl = null;
        await dialog.open({
            title: t.sysProxyBypassTitle || 'System Proxy Bypass',
            trackChanges: true, // 有「保存」的表单 —— 改了之后点外面 / Esc 不关
            description: t[copy.desc] || t.sysProxyBypassDesc || '',
            size: 'lg',
            showClose: true,
            body: (bodyEl) => {
                textarea = document.createElement('textarea');
                textarea.rows = 8;
                textarea.className = 'textarea-common w-full';
                textarea.placeholder = t[copy.placeholder] || t.sysProxyBypassPlaceholder || '';
                textarea.value = currentText;
                textarea.spellcheck = false;
                bodyEl.appendChild(textarea);
                errorEl = document.createElement('div');
                errorEl.className = 'dialog-field-error';
                errorEl.setAttribute('aria-live', 'polite');
                errorEl.hidden = true;
                bodyEl.appendChild(errorEl);
                textarea.addEventListener('input', () => { if (errorEl) errorEl.hidden = true; });
            },
            actions: [
                { label: t.cancel || 'Cancel', variant: 'ghost', value: null },
                {
                    label: t.save || 'Save',
                    variant: 'primary',
                    closeOnClick: false,
                    onClick: async (ctx) => {
                        ctx.setBusy(true);
                        // One entry per line → canonical comma list (trim, drop blanks/dupes).
                        const entries = (textarea?.value || '')
                            .split('\n')
                            .map((s) => s.trim())
                            .filter(Boolean);
                        const invalid = invalidBypassEntries(entries);
                        if (invalid.length > 0) {
                            ctx.setBusy(false);
                            if (errorEl) {
                                errorEl.textContent = `${t.sysProxyBypassInvalid || 'One entry per line; entries cannot contain spaces, commas, semicolons or quotes'}: ${invalid.join('  ')}`;
                                errorEl.hidden = false;
                            }
                            return;
                        }
                        const canonical = [...new Set(entries)].join(',');
                        const res = await saveSetting('sys_proxy_bypass', canonical);
                        if (!res.ok) {
                            ctx.setBusy(false);
                            showNotification(withDetail(t.errorPrefix || 'Error', res.error || ''), 'error');
                            return;
                        }
                        // Re-apply immediately so the new list takes effect without a manual
                        // off/on cycle — but re-check live ownership first instead
                        // of trusting the cached flag. If an external program took the proxy
                        // over in the meantime we must NOT grab it back; only re-apply when we
                        // still own it. (the ownership check lives in the shared helper.)
                        // ⭐ 以前不管重新应用成没成功都说「已保存」。
                        const applied = await repointSystemProxyIfOwned();
                        if (applied === 'failed') {
                            showNotification(t.sysProxyBypassSavedNotApplied || 'Bypass list saved, but it could not be applied to the system proxy yet — it will apply the next time the system proxy is turned on.', 'warning');
                        } else {
                            showNotification(t.sysProxyBypassSaved || 'Bypass list saved', 'success');
                        }
                        ctx.close(true);
                    },
                },
            ],
        });
    });
}
