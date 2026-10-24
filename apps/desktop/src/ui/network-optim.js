// @ts-check
/**
 * Network Optimization module.
 * Allows users to apply/revert TCP parameter tuning from the settings page.
 */

import { invoke } from '../api.js';
import { showNotification, showConfirmModal } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import * as dialog from './overlay/dialog.js';
import { saveSetting } from './settings-helpers.js';
import { appStore } from './state.js';
import { t } from '../i18n.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { toError } from '../types/guards.js';
import { isMac, isWindows } from './platform.js';

let isApplied = false;
let isLoading = false;
/** 最近一次状态检查的逐项明细(悬停在状态点上可见)。 */
let statusDetails = '';

/** @type {Promise<boolean>|null} Cached status check promise to avoid duplicate IPC calls */
let statusCheckPromise = null;

/**
 * 弹窗里「将要修改的项目」与说明按平台给 —— 以前三端都显示 Linux 的五项(HyStart、缓冲区……),
 * 而 Windows 实际改的是 netsh 的五项、macOS 是三个 sysctl。
 * @param {'windows'|'macos'|'linux'} platform
 * @returns {{ changes: string[], info: string }}
 */
export function networkOptimCopyKeys(platform) {
    // 键名逐个写出(不用模板拼接)—— `check:i18n-orphans` 与 grep 都只认得字面量。
    if (platform === 'windows') {
        return {
            changes: ['networkOptimWinChange1', 'networkOptimWinChange2', 'networkOptimWinChange3', 'networkOptimWinChange4', 'networkOptimWinChange5'],
            info: 'networkOptimModalInfoWindows',
        };
    }
    if (platform === 'macos') {
        return {
            changes: ['networkOptimMacChange1', 'networkOptimMacChange2', 'networkOptimMacChange3'],
            info: 'networkOptimModalInfoMac',
        };
    }
    return {
        changes: ['networkOptimChange1', 'networkOptimChange2', 'networkOptimChange3', 'networkOptimChange4', 'networkOptimChange5'],
        info: 'networkOptimModalInfoLinux',
    };
}

/**
 * Check current optimization status from the backend.
 * Caches the promise to prevent redundant concurrent IPC calls during startup.
 * @returns {Promise<boolean>}
 */
async function checkStatus() {
    if (statusCheckPromise) return statusCheckPromise;
    statusCheckPromise = _checkStatusInner();
    try {
        return await statusCheckPromise;
    } finally {
        statusCheckPromise = null;
    }
}

async function _checkStatusInner() {
    try {
        const result = await invoke(COMMANDS.CHECK_NET_OPTIM_STATUS);
        isApplied = result?.applied === true;
        statusDetails = typeof result?.details === 'string' ? result.details : '';
        return isApplied;
    } catch (err) {
        isApplied = false;
        statusDetails = String(err);
        return false;
    }
}

/**
 * Update UI elements to reflect current state.
 */
function updateUI() {
    const btn = /** @type {HTMLButtonElement|null} */ (document.getElementById('network-optim-btn'));
    const dot = document.getElementById('network-optim-status-dot');
    if (!btn || !dot) return;

    if (isLoading) {
        btn.disabled = true;
        btn.classList.add('opacity-50');
        return;
    }

    btn.disabled = false;
    btn.classList.remove('opacity-50');
    // 逐项明细放在状态点的悬停提示里(哪一项没生效一眼可见)。
    if (statusDetails) dot.title = statusDetails;
    else dot.removeAttribute('title');

    if (isApplied) {
        dot.className = 'w-2 h-2 rounded-full bg-green-500 transition-colors';
        const span = document.createElement('span');
        span.setAttribute('data-i18n', 'networkOptimRevert');
        span.textContent = t('networkOptimRevert');
        btn.replaceChildren(span);
    } else {
        dot.className = 'w-2 h-2 rounded-full bg-[var(--text-tertiary)] transition-colors';
        const span = document.createElement('span');
        span.setAttribute('data-i18n', 'networkOptimApply');
        span.textContent = t('networkOptimApply');
        btn.replaceChildren(span);
    }
}

/**
 * Show the apply confirmation modal with details and auto-apply checkbox.
 */
async function showApplyModal() {
    const autoApplyChecked = appStore.get('networkOptimAutoApply');
    let autoApplyValue = autoApplyChecked;

    // P2:直迁 dialog.open —— 内容原本即 DOM 构建,移入 body(去掉 #modal-confirm 复显);Cancel/OK 走 footer actions。
    const result = await dialog.open({
        title: t('networkOptimModalTitle'),
        size: 'lg',
        body: (bodyEl) => {
            const wrapper = document.createElement('div');
            wrapper.className = 'space-y-4 text-sm text-[var(--text-secondary)]';

            const desc = document.createElement('p');
            desc.className = 'text-[var(--text-secondary)]';
            desc.textContent = t('networkOptimModalDesc');
            wrapper.appendChild(desc);

            const changesBox = document.createElement('div');
            changesBox.className = 'bg-[var(--jiojiopaw-bg-input)] rounded-lg p-4 space-y-2 text-xs';
            const changesTitle = document.createElement('h4');
            changesTitle.className = 'font-normal text-[var(--text-primary)]';
            changesTitle.textContent = t('networkOptimModalChanges');
            changesBox.appendChild(changesTitle);
            const ul = document.createElement('ul');
            ul.className = 'space-y-1 text-[var(--text-secondary)] list-disc list-inside';
            const copy = networkOptimCopyKeys(isWindows() ? 'windows' : isMac() ? 'macos' : 'linux');
            for (const key of copy.changes) {
                const li = document.createElement('li');
                li.textContent = t(key);
                ul.appendChild(li);
            }
            changesBox.appendChild(ul);
            wrapper.appendChild(changesBox);

            const infoBox = document.createElement('div');
            infoBox.className = 'bg-blue-500/10 border border-blue-500/20 rounded-lg p-3 text-xs text-blue-400';
            infoBox.textContent = t(copy.info);
            wrapper.appendChild(infoBox);

            const label = document.createElement('label');
            label.className = 'flex items-center gap-3 cursor-pointer';
            const checkbox = document.createElement('input');
            checkbox.type = 'checkbox';
            checkbox.id = 'network-optim-auto-apply';
            checkbox.className = 'paw-check';
            checkbox.checked = autoApplyChecked;
            checkbox.addEventListener('change', () => {
                autoApplyValue = checkbox.checked;
            });
            const labelSpan = document.createElement('span');
            labelSpan.className = 'text-[var(--text-secondary)] text-sm';
            labelSpan.textContent = t('networkOptimAutoApply');
            label.appendChild(checkbox);
            label.appendChild(labelSpan);
            wrapper.appendChild(label);

            bodyEl.appendChild(wrapper);
        },
        actions: [
            { label: t('cancel') || 'Cancel', variant: 'ghost', value: false },
            { label: t('confirm') || 'OK', variant: 'primary', value: true },
        ],
    });

    if (!result) return; // User canceled

    // Use the closure variable instead of querying DOM (element is removed after modal closes)
    // saveSetting 永不 reject → 必须查 {ok}(F1:原 try/catch 对落盘失败是死代码)。
    const saveRes = await saveSetting('network_optim_auto_apply', autoApplyValue);
    if (!saveRes.ok) {
        showNotification(withDetail(t('networkOptimApplyFailed'), toError(saveRes.error).message), 'error');
        return;
    }
    appStore.set('networkOptimAutoApply', autoApplyValue);

    // Apply optimizations
    await applyOptimizations();
}

/**
 * Show the revert confirmation modal.
 */
async function showRevertModal() {
    const confirmed = await showConfirmModal(
        t('networkOptimRevertTitle'),
        t('networkOptimRevertDesc')
    );
    if (!confirmed) return;
    await revertOptimizations();
}

/**
 * Apply network optimizations.
 */
async function applyOptimizations() {
    isLoading = true;
    updateUI();
    try {
        await invoke(COMMANDS.APPLY_NET_OPTIM);
        isApplied = true;
        showNotification(t('networkOptimApplied'), 'success');
    } catch (e) {
        const error = toError(e);
        const msg = error.message || error.toString();
        if (msg.toLowerCase().includes('canceled') || msg.toLowerCase().includes('cancelled')) {
            showNotification(t('networkOptimCanceled'), 'info');
        } else {
            showNotification(withDetail(t('networkOptimApplyFailed'), msg), 'error');
        }
    } finally {
        isLoading = false;
        // 按读回来的真实状态画点与按钮(部分没生效 ⇒ 不是绿点)。
        await checkStatus();
        updateUI();
    }
}

/**
 * Revert network optimizations.
 */
async function revertOptimizations() {
    isLoading = true;
    updateUI();
    try {
        await invoke(COMMANDS.REVERT_NET_OPTIM);
        isApplied = false;
        // ⭐ 还原后「启动时自动应用」还开着 ⇒ 下次启动又自动应用回去。还原即关掉它。
        if (appStore.get('networkOptimAutoApply')) {
            const saved = await saveSetting('network_optim_auto_apply', false);
            if (saved.ok) appStore.set('networkOptimAutoApply', false);
        }
        showNotification(t('networkOptimReverted'), 'success');
    } catch (e) {
        const error = toError(e);
        const msg = error.message || error.toString();
        if (msg.toLowerCase().includes('canceled') || msg.toLowerCase().includes('cancelled')) {
            showNotification(t('networkOptimCanceled'), 'info');
        } else {
            showNotification(withDetail(t('networkOptimRevertFailed'), msg), 'error');
        }
    } finally {
        isLoading = false;
        await checkStatus();
        updateUI();
    }
}

/**
 * Initialize the network optimization UI.
 * Call this from settings.js initSettings().
 */
export async function initNetworkOptim() {
    const btn = document.getElementById('network-optim-btn');
    if (!btn) return;

    // 先接线、按钮先显示为「查询中」(禁用);以前要等状态查完才接线,期间点了没反应也不显示禁用。
    btn.addEventListener('click', () => {
        if (isLoading) return;
        if (isApplied) {
            showRevertModal();
        } else {
            showApplyModal();
        }
    });
    isLoading = true;
    updateUI();
    try {
        await checkStatus();
    } finally {
        isLoading = false;
        updateUI();
    }
}

/**
 * Auto-apply optimizations on startup if enabled.
 * Call this from the app initialization flow.
 */
export async function autoApplyIfNeeded() {
    const autoApply = appStore.get('networkOptimAutoApply');
    if (!autoApply) return;
    // ⭐ 每个进程只做一次 —— 轻量模式关窗再开会重新加载前端(以前每次都再试,mac / Linux 每次弹密码框)。
    if (!(await invoke(COMMANDS.NET_OPTIM_CLAIM_AUTO_APPLY).catch(() => true))) return;

    const applied = await checkStatus();
    if (applied) {
        isApplied = true;
        updateUI();
        return;
    }

    try {
        // ⭐ Windows 上 netsh 改 TCP 全局参数要管理员 —— 非管理员进程每次启动都注定失败
        // (5 条 warn),先问一句,不行就说一次、不去撞。探测本身出错时照旧尝试。
        if (isWindows() && !(await invoke(COMMANDS.IS_PROCESS_ELEVATED).catch(() => true))) {
            showNotification(t('networkOptimAutoApplyNeedsAdmin'), 'warning');
            return;
        }
        await invoke(COMMANDS.APPLY_NET_OPTIM);
        isApplied = true;
        updateUI();
    } catch (err) {
        // ⛔ 以前 `catch {}` 静默吞掉 —— 失败只在 console,打包版看不到。
        showNotification(withDetail(t('networkOptimApplyFailed'), toError(err).message), 'warning');
    }
}
