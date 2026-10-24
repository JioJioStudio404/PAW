// @ts-check
/**
 * Deep links (`clash://` / `jiojiopaw://`).
 *
 * ⭐ The backend keeps every deep link in a pending queue; the `deep-link-pending` event is only a
 * doorbell and carries nothing. So: register the doorbell listener FIRST, then take the queue once
 * on our own (a cold-start link was queued long before this page existed), and take again on every
 * ring. Taking empties the queue, so nothing is handled twice. Before this the backend emitted
 * the payload itself, and a cold-start link arrived before any listener did.
 */

import { listen, invoke } from '../api.js';
import { showNotification, showConfirmModal } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { translations } from '../i18n.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { apiLogger } from '../utils/logger.js';
import { appStore } from './state.js';
import { invalidateConfigsCache } from './cache.js';
import { Bus, Events } from './events.js';

/**
 * @typedef {Object} DeepLinkPayload
 * @property {string} action
 * @property {string} url
 * @property {string} name
 */

/** One drain at a time; a ring during a drain triggers one more pass after it. */
let draining = /** @type {Promise<void> | null} */ (null);
let ringAgain = false;

async function drainOnce() {
    /** @type {DeepLinkPayload[]} */
    const links = await invoke(COMMANDS.TAKE_PENDING_DEEP_LINKS).catch((/** @type {unknown} */ err) => {
        apiLogger.warn('[DeepLink] take_pending_deep_links failed', err);
        // 以前只写控制台 —— 打包版没有 devtools,等于什么都没留下
        const tl = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
        showNotification(withDetail(tl.deepLinkReadFailed || 'Could not read the incoming import link', err), 'error');
        return [];
    });
    for (const { action, url, name } of Array.isArray(links) ? links : []) {
        if (action === 'install-config') {
            await handleInstallConfig(url, name);
        } else {
            apiLogger.warn(`[DeepLink] Unknown action: ${action}`);
            const tl = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
            showNotification(withDetail(tl.deepLinkUnknownAction || 'Unsupported import link', action), 'warning');
        }
    }
}

/** Take and handle everything waiting (serialised: confirmations never overlap). */
export function drainPendingDeepLinks() {
    if (draining) {
        ringAgain = true;
        return draining;
    }
    draining = (async () => {
        do {
            ringAgain = false;
            await drainOnce();
        } while (ringAgain);
    })().finally(() => {
        draining = null;
    });
    return draining;
}

/**
 * Listen for the doorbell, then take whatever is already waiting. Call once during startup.
 * @returns {Promise<() => void>} Unlisten function
 */
export async function initDeepLink() {
    const unlisten = await listen('deep-link-pending', () => {
        void drainPendingDeepLinks();
    });
    await drainPendingDeepLinks();
    return unlisten;
}

/**
 * Handle an install-config deep link: confirm, then download like the subscriptions page does.
 *
 * @param {string} url - The subscription URL
 * @param {string} name - The subscription name
 */
async function handleInstallConfig(url, name) {
    /** @type {Record<string, string>} */
    const all = /** @type {any} */ (translations);
    const t = /** @type {any} */ (all)[appStore.get('currentLang')] || /** @type {any} */ (all).en;

    const displayName = name || 'Subscription';
    const confirmed = await showConfirmModal(
        t.deepLinkTitle || 'Import from Deep Link',
        `${t.deepLinkConfirm || 'Import configuration from'}: ${displayName}\n${url}`,
    );
    if (!confirmed) return;

    showNotification(t.notifDownloadingSub || 'Downloading subscription...');
    try {
        // 与订阅页「添加订阅」一样不带伪装 ⇒ 后端「自动」:先用默认的 Clash Verge,被机场拒绝时
        // 自动换一家并记到这条订阅上。全局伪装已取消。
        /** @type {Record<string, unknown>} */
        const args = { url, name: displayName, overwrite: false };
        await invoke(COMMANDS.DOWNLOAD_SUB, args);
        // The profile list changed (not the running config): the subscriptions page redraws on this.
        invalidateConfigsCache();
        Bus.emit(Events.PROFILES_CHANGED, {});
        showNotification(t.notifSubSuccess || 'Subscription added successfully', 'success');
    } catch (err) {
        // 直接交给 withDetail(以前先 `toString()` ⇒ 带着「Error: 」前缀)
        showNotification(withDetail(t.notifSubFailed || 'Failed to download subscription', err), 'error');
    }
}
