// @ts-check
/**
 * Navigation logic - page switching and sidebar initialization.
 * Extracted from ui.js lines ~81-86, ~594-630.
 *
 * @module ui/navigation
 */

import { setup3DEffect } from './3d-effect.js';
import { closeOpenDropdown } from './dropdown.js';
import { subscribeToErrors } from '../modules/backend-events.js';

/**
 * Switch the visible page by pageId.
 * Direct hidden toggle — no opacity transition to prevent flicker.
 *
 * @param {string} pageId - The data-page attribute value of the target page
 */
export function switchPage(pageId) {
    // portal 到 <body> 的下拉菜单不随页面隐藏 —— 换页前先收起。
    closeOpenDropdown();
    const pages = document.querySelectorAll('[data-page]');
    pages.forEach(p => {
        if (p.getAttribute('data-page') === pageId) {
            p.classList.remove('hidden');
        } else {
            p.classList.add('hidden');
        }
    });
}

/**
 * Initialize sidebar navigation.
 * Sets up click handlers on [data-nav] items and applies 3D hover effects.
 * When a nav item is clicked, it updates active styling and switches pages.
 * Page-specific initialization callbacks are triggered on navigation.
 * Page-specific destroy callbacks are triggered when leaving a page.
 *
 * @param {Object} [callbacks] - Optional page-specific init/destroy callbacks
 * @param {Function} [callbacks.onProxies] - Called when navigating to proxies page
 * @param {Function} [callbacks.onAdvanced] - Called when navigating to advanced page
 * @param {Function} [callbacks.onHome] - Called when navigating to home page
 * @param {Function} [callbacks.onConnections] - Called when navigating to connections page
 * @param {Function} [callbacks.onNodes] - Called when navigating to nodes page
 * @param {Function} [callbacks.onProxychain] - Called when navigating to proxy-chain page
 * @param {Function} [callbacks.onUnlock] - Called when navigating to unlock-test page
 * @param {Function} [callbacks.onIpOptimize] - Called when navigating to the IP-optimization page
 * @param {Function} [callbacks.onSubscriptions] - Called when navigating to the subscriptions page
 * @param {Function} [callbacks.onRules] - Called when navigating to rules page
 * @param {Function} [callbacks.onLogs] - Called when navigating to logs page
 * @param {Function} [callbacks.onLeaveLogs] - Called when navigating away from logs page
 * @param {Function} [callbacks.onLeaveProxies] - Called when navigating away from proxies page
 * @param {Function} [callbacks.onLeaveHome] - Called when navigating away from the dashboard
 * @param {Function} [callbacks.onLeaveNodes] - Called when navigating away from nodes page
 * @param {Function} [callbacks.onLeaveProxychain] - Called when navigating away from proxy-chain page
 */
export function initNavigation(callbacks = {}) {
    const navItems = document.querySelectorAll('[data-nav]');

    // Apply 3D effect to sidebar icons
    setup3DEffect(navItems);

    /** @type {string|null} Track the current page for leave callbacks */
    let currentPage = null;

    // 「运行日志」红点(安静 UI · doc 30):有新 error/warning 且用户不在日志页时点亮,
    // 进日志页即清 —— 被动未读标记,非弹出式通知。
    const logsNav = document.querySelector('[data-nav="logs"]');
    const logsBadge = logsNav?.querySelector('.nav-badge') ?? null;
    /** @param {boolean} show */
    const setLogsBadge = (show) => { logsBadge?.classList.toggle('hidden', !show); };
    subscribeToErrors(() => { if (currentPage !== 'logs') setLogsBadge(true); });

    navItems.forEach(item => {
        item.addEventListener('click', () => {
            const targetPage = item.getAttribute('data-nav');

            // Fire leave callback for the previous page
            if (currentPage === 'logs' && targetPage !== 'logs' && callbacks.onLeaveLogs) {
                callbacks.onLeaveLogs();
            }
            if (currentPage === 'proxies' && targetPage !== 'proxies' && callbacks.onLeaveProxies) {
                callbacks.onLeaveProxies();
            }
            if (currentPage === 'home' && targetPage !== 'home' && callbacks.onLeaveHome) {
                callbacks.onLeaveHome();
            }
            if (currentPage === 'nodes' && targetPage !== 'nodes' && callbacks.onLeaveNodes) {
                callbacks.onLeaveNodes();
            }
            if (currentPage === 'proxychain' && targetPage !== 'proxychain' && callbacks.onLeaveProxychain) {
                callbacks.onLeaveProxychain();
            }

            // Update nav item active styling
            navItems.forEach(i => {
                i.classList.remove('bg-[var(--jiojiopaw-bg-muted)]', 'text-[var(--text-primary)]', 'shadow-lg', 'ring-1', 'ring-[var(--jiojiopaw-border-strong)]');
                i.classList.add('text-[var(--text-muted)]');
                i.removeAttribute('aria-current');
            });
            item.classList.add('bg-[var(--jiojiopaw-bg-muted)]', 'text-[var(--text-primary)]', 'shadow-lg', 'ring-1', 'ring-[var(--jiojiopaw-border-strong)]');
            item.classList.remove('text-[var(--text-muted)]');
            item.setAttribute('aria-current', 'page');

            // Switch page
            if (targetPage) switchPage(targetPage);
            currentPage = targetPage;

            // 进入日志页即清「运行日志」红点
            if (targetPage === 'logs') setLogsBadge(false);

            // Trigger page-specific callbacks
            if (targetPage === 'proxies' && callbacks.onProxies) {
                callbacks.onProxies();
            } else if (targetPage === 'advanced' && callbacks.onAdvanced) {
                callbacks.onAdvanced();
            } else if (targetPage === 'home' && callbacks.onHome) {
                callbacks.onHome();
            } else if (targetPage === 'connections' && callbacks.onConnections) {
                callbacks.onConnections();
            } else if (targetPage === 'logs' && callbacks.onLogs) {
                callbacks.onLogs();
            } else if (targetPage === 'nodes' && callbacks.onNodes) {
                callbacks.onNodes();
            } else if (targetPage === 'proxychain' && callbacks.onProxychain) {
                callbacks.onProxychain();
            } else if (targetPage === 'unlock' && callbacks.onUnlock) {
                callbacks.onUnlock();
            } else if (targetPage === 'ipopt' && callbacks.onIpOptimize) {
                // 「IP 优选」页。
                callbacks.onIpOptimize();
            } else if (targetPage === 'rules' && callbacks.onRules) {
                // 第二部分:「规则与分组」页。
                callbacks.onRules();
            } else if (targetPage === 'subscriptions' && callbacks.onSubscriptions) {
                // 以前进入订阅页**不触发任何渲染**(只切 hidden),页面停在启动时画的那一版。
                callbacks.onSubscriptions();
            }
        });
    });
}
